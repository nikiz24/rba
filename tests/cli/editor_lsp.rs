//! An opt-in process-level test. The regular suite needs no editor components.
use super::*;
use std::{
    env,
    io::{BufRead, BufReader, Read},
    process::Child,
    sync::mpsc,
    thread,
    time::Instant,
};

struct Server {
    child: Child,
    inbox: mpsc::Receiver<Value>,
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Server {
    fn start(s: &Sandbox, dir: &Path) -> Self {
        let binary = Path::new(RBA).parent().unwrap().to_path_buf();
        let path = env::join_paths(
            std::iter::once(binary).chain(env::split_paths(&env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let mut child = s
            .cmd("rust-analyzer")
            .current_dir(dir)
            .env("PATH", path)
            .env("RAYON_NUM_THREADS", "2")
            // The intentional E0308 is checked on the protocol stream.
            .env("RA_LOG", "off")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("install rust-analyzer first");
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let (tx, inbox) = mpsc::channel();
        thread::spawn(move || {
            let mut line = String::new();
            let mut length = 0;
            loop {
                line.clear();
                if !matches!(out.read_line(&mut line),Ok(n) if n>0) {
                    break;
                }
                if let Some(n) = line.strip_prefix("Content-Length:") {
                    length = n.trim().parse().unwrap();
                } else if line.trim().is_empty() {
                    let mut bytes = vec![0; length];
                    if out.read_exact(&mut bytes).is_err()
                        || tx.send(serde_json::from_slice(&bytes).unwrap()).is_err()
                    {
                        break;
                    }
                }
            }
        });
        Self { child, inbox }
    }

    fn send(&mut self, mut value: Value) {
        value["jsonrpc"] = json!("2.0");
        let body = value.to_string();
        write!(
            self.child.stdin.as_mut().unwrap(),
            "Content-Length: {}\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();
    }

    fn wait_for(&mut self, mut predicate: impl FnMut(&Value) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let value = self
                .inbox
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("rust-analyzer closed or timed out");
            if value.get("method").is_some() && value.get("id").is_some() {
                self.send(json!({"id":value["id"],"result":null}));
            } else if predicate(&value) {
                return;
            }
        }
    }
}

fn uri(path: &Path) -> String {
    let mut url = "file://".to_string();
    for b in path.as_os_str().as_encoded_bytes() {
        if b.is_ascii_alphanumeric() || b"/._-".contains(b) {
            url.push(*b as char)
        } else {
            url.push_str(&format!("%{b:02X}"))
        }
    }
    url
}

#[test]
#[ignore = "requires rust-analyzer and rust-src toolchain components"]
fn rust_analyzer_reports_and_clears_type_errors() {
    let s = Sandbox::new();
    let dir = fixture(&s);
    let file = dir.join("src/lib.rs");
    let source = uri(&file);
    let mut config = settings(&s, &["--lsp"]);
    config["cachePriming"] = json!({"enable":false});
    config["numThreads"] = json!(2);
    let check_cmd = config["check"]["overrideCommand"].clone();
    check(&s, &dir, &check_cmd, 0);
    let broken = VALID.replace("u32", "bool");
    fs::write(&file, &broken).unwrap();
    let mut server = Server::start(&s, &dir);
    server.send(json!({"id":1,"method":"initialize","params":{
        "processId":std::process::id(),"rootUri":uri(&dir),
        "workspaceFolders":[{"uri":uri(&dir),"name":"editor"}],
        "capabilities":{"window":{"workDoneProgress":true},"workspace":{"workspaceFolders":true},"textDocument":{"publishDiagnostics":{"relatedInformation":true}}},
        "initializationOptions":config
    }}));
    server.wait_for(|m| m["id"] == 1 && m.get("result").is_some());
    server.send(json!({"method":"initialized","params":{}}));
    server.send(json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":source,"languageId":"rust","version":1,"text":broken}}}));
    let save = json!({"method":"textDocument/didSave","params":{"textDocument":{"uri":source}}});
    server.send(save.clone());
    let diagnostic = |m: &Value| {
        m["method"] == "textDocument/publishDiagnostics" && m["params"]["uri"] == source
    };
    server.wait_for(|m| {
        diagnostic(m)
            && m["params"]["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d["source"] == "rustc" && d["code"] == "E0308")
    });
    fs::write(&file, VALID).unwrap();
    server.send(json!({"method":"textDocument/didChange","params":{"textDocument":{"uri":source,"version":2},"contentChanges":[{"text":VALID}]}}));
    server.send(save);
    // rust-analyzer can clear diagnostics as soon as the first target
    // succeeds. Shutting down then cancels the remaining --all-targets work.
    let (mut cleared, mut started, mut finished) = (false, false, false);
    server.wait_for(|m| {
        cleared |= diagnostic(m) && m["params"]["diagnostics"] == json!([]);
        if m["method"] == "$/progress"
            && m["params"]["token"]
                .as_str()
                .is_some_and(|t| t.contains("/flycheck/"))
        {
            let kind = &m["params"]["value"]["kind"];
            started |= kind == "begin";
            finished |= started && kind == "end";
        }
        cleared && finished
    });
    server.send(json!({"id":2,"method":"shutdown","params":null}));
    server.wait_for(|m| m["id"] == 2);
    server.send(json!({"method":"exit","params":null}));
    drop(server);
    // A second, native Cargo cache can also report fresh after an editor
    // save. Verify the CLI is still selecting the original shared build.
    let report = ok(s.rba(&["doctor", "--json"]).current_dir(&dir));
    let route: Value = serde_json::from_slice(&report.stdout).unwrap();
    assert_eq!(route["route"], "shared", "{route}");
    all_fresh(&check(&s, &dir, &check_cmd, 0));
    assert!(!dir.join("target/debug/deps").exists());
    assert!(!dir.join("target/debug/.cargo-build-lock").exists());
}
