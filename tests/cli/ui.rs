use super::*;
use std::{
    io::{BufRead, BufReader, Read},
    net::TcpStream,
    process::Child,
};

fn value(command: &mut Command) -> Value {
    serde_json::from_slice(&ok(command).stdout).unwrap()
}

#[test]
fn doctor_distinguishes_native_explicit_and_blocked_builds() {
    let s = Sandbox::new();
    let dir = s.workspace("local");
    let mut cmd = s.rba(&["doctor", "--json"]);
    assert_eq!(value(&mut cmd)["route"], "none");
    assert!(value(&mut cmd)["cache_busy"].is_null());
    cmd.current_dir(&dir);
    assert_eq!(
        value(cmd.env("CARGO_TARGET_DIR", s.0.join("other")))["route"],
        "native"
    );
    cmd.env_remove("CARGO_TARGET_DIR")
        .env("RBA_MIN_FREE_MIB", "1000000000");
    let blocked = value(&mut cmd);
    assert_eq!(blocked["route"], "blocked");
    assert!(
        blocked["reason"]
            .as_str()
            .unwrap()
            .contains("low disk space")
    );
    ok(s.cmd("cargo").current_dir(&dir).arg("check"));
    let native = value(&mut cmd);
    assert_eq!(native["route"], "native");
    assert_eq!(
        native["build_dir"],
        json!(dir.canonicalize().unwrap().join("target"))
    );
    assert!(!s.0.join("cache").exists());
}

#[test]
fn snapshot_is_private_and_never_overwrites_files() {
    let s = Sandbox::new();
    let out = s.0.join("report.html");
    #[cfg(unix)]
    let dir = s.0.join("work</script><b>unsafe");
    #[cfg(not(unix))]
    let dir = s.0.join("work");
    fs::create_dir_all(&dir).unwrap();
    let mut command = s.rba(&["ui", "--export"]);
    command.arg(&out).current_dir(&dir);
    ok(&mut command);
    let doc = fs::read_to_string(&out).unwrap();
    assert!(doc.contains("Rust Build Assistant"));
    let encoded = doc
        .split_once("id=\"snapshot\">")
        .unwrap()
        .1
        .split_once("</script>")
        .unwrap()
        .0;
    assert!(!encoded.contains('<'));
    let data: Value = serde_json::from_str(encoded).unwrap();
    assert_eq!(data["project"]["cwd"], json!(dir.canonicalize().unwrap()));
    assert_eq!(data["report"]["managed_bytes"], 0);
    assert!(!s.0.join("cache").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(out.metadata().unwrap().permissions().mode() & 0o077, 0);
    }
    fs::write(&out, "keep").unwrap();
    assert!(!command.output().unwrap().status.success());
    assert_eq!(fs::read_to_string(&out).unwrap(), "keep");
}

struct Server {
    child: Child,
    host: String,
    token: String,
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Server {
    fn start(cmd: &mut Command) -> Self {
        let mut child = cmd.stdout(Stdio::piped()).spawn().unwrap();
        let mut url = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut url)
            .unwrap();
        let (host, token) = url
            .trim()
            .strip_prefix("http://")
            .unwrap()
            .split_once("/#")
            .unwrap();
        assert!(host.starts_with("127.0.0.1:"));
        Self {
            child,
            host: host.into(),
            token: token.into(),
        }
    }
    fn send(
        &self,
        method: &str,
        path: &str,
        host: &str,
        origin: &str,
        token: &str,
    ) -> (u16, String) {
        let mut socket = TcpStream::connect(&self.host).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        write!(socket,"{method} /{path} HTTP/1.1\r\nHost: {host}\r\nOrigin: http://{origin}\r\nX-RBA-Session: {token}\r\nContent-Length: 0\r\n\r\n").unwrap();
        let mut out = String::new();
        socket.read_to_string(&mut out).unwrap();
        let (head, body) = out.split_once("\r\n\r\n").unwrap();
        (
            head.split_whitespace().nth(1).unwrap().parse().unwrap(),
            body.into(),
        )
    }
    fn post(&self, path: &str, status: u16) -> Value {
        let (code, body) = self.send("POST", path, &self.host, &self.host, &self.token);
        assert_eq!(code, status, "{path} {body}");
        serde_json::from_str(&body).unwrap()
    }
}

#[test]
fn local_ui_requires_a_session_and_confirms_only_the_latest_preview() {
    let s = Sandbox::new();
    let dir = s.workspace("demo");
    ok(s.rba(&["cargo", "check"]).current_dir(&dir));
    let slot = s.slot(&dir);
    let binary = slot.join("build/binary");
    File::create(&binary).unwrap().set_len(64 << 20).unwrap();
    let mut server = Server::start(s.rba(&["ui", "--no-open"]).current_dir(&dir));
    let host = &server.host;
    let (_, html) = server.send("GET", "", host, host, "");
    assert!(!html.contains(&server.token) && !html.contains(dir.to_str().unwrap()));
    assert_eq!(server.send("POST", "state", host, host, "wrong").0, 403);
    assert_eq!(
        server
            .send("POST", "state", host, "unrelated.invalid", &server.token)
            .0,
        403
    );
    assert_eq!(
        server
            .send("POST", "state", "unrelated.invalid", host, &server.token)
            .0,
        403
    );
    assert_eq!(
        server.send("GET", "save/1", host, host, &server.token).0,
        403
    );
    server.post("gc/apply", 400);
    server.post("save/0", 400);
    let snapshot = server.post("state", 200);
    assert_eq!(snapshot["project"]["route"], "private");
    let cli = value(&mut s.rba(&["gc", "--json"]));
    assert_eq!(snapshot["report"]["entries"], cli["entries"]);
    let draft = server.post("preview/32/0", 200);
    let cli = value(
        s.rba(&["gc", "--strict", "--json"])
            .env("RBA_MAX_MIB", "32"),
    );
    assert_eq!(draft["entries"], cli["entries"]);
    assert_eq!(draft["entries"][0]["action"], "would-remove");
    assert!(!s.0.join("cache/v1/storage.json").exists());
    server.post("preview/16/0", 200);
    server.post("save/1", 400);
    server.post("save/2", 200);
    server.post("save/2", 400);
    assert!(binary.exists());
    assert_eq!(
        value(&mut s.rba(&["gc", "--json"]))["budget_bytes"],
        16 << 20
    );
    server.post("preview/reset", 200);
    ok(&mut s.rba(&["storage", "--strict", "--max-mib", "100"]));
    server.post("save/3", 400);
    assert_eq!(
        value(&mut s.rba(&["gc", "--json"]))["budget_bytes"],
        100 << 20
    );
    server.post("preview/reset", 200);
    server.post("save/4", 200);
    assert!(!s.0.join("cache/v1/storage.json").exists());
    server.post("close", 200);
    assert!(server.child.wait().unwrap().success());
}

#[test]
fn overridden_storage_cannot_be_written_through_the_ui() {
    let s = Sandbox::new();
    let server = Server::start(s.rba(&["ui", "--no-open"]).env("RBA_MAX_MIB", "64"));
    assert_eq!(
        server.post("state", 200)["overrides"],
        json!(["RBA_MAX_MIB"])
    );
    assert!(server.post("preview/2/0", 200)["revision"].is_null());
    server.post("save/1", 400);
    assert!(!s.0.join("cache").exists());
}

#[cfg(unix)]
#[test]
fn dashboard_reuses_cargo_layout_and_preview_does_not_rescan_external_dirs() {
    let s = Sandbox::new();
    let dir = s.workspace("local");
    fs::create_dir_all(dir.join("target")).unwrap();
    let server = Server::start(&mut traced_cargo(&s, &dir, &["ui", "--no-open"]));
    let snapshot = server.post("state", 200);
    assert!(snapshot["report"]["unmanaged"].is_null());
    let contents = server.post("external", 200);
    let external = contents.as_array().unwrap();
    assert!(
        external
            .iter()
            .any(|row| row["path"] == json!(dir.canonicalize().unwrap().join("target")))
    );
    let preview = server.post("preview/64/0", 200);
    assert_eq!(preview["unmanaged"], json!([]));
    assert_eq!(fs::read_to_string(s.0.join("trace")).unwrap(), "metadata\n");
    assert!(!s.0.join("cache").exists());
}

#[test]
fn two_dashboard_windows_cannot_overwrite_the_same_preview() {
    let s = Sandbox::new();
    let a = Server::start(&mut s.rba(&["ui", "--no-open"]));
    let b = Server::start(&mut s.rba(&["ui", "--no-open"]));
    a.post("preview/64/0", 200);
    b.post("preview/128/0", 200);
    let save = |server: &Server| {
        server
            .send("POST", "save/1", &server.host, &server.host, &server.token)
            .0
    };
    let (first, second) = std::thread::scope(|scope| {
        let task = scope.spawn(|| save(&a));
        let second = save(&b);
        (task.join().unwrap(), second)
    });
    assert!(matches!((first, second), (200, 400) | (400, 200)));
    let budget = if first == 200 { 64 } else { 128 };
    assert_eq!(
        value(&mut s.rba(&["gc", "--json"]))["budget_bytes"],
        budget << 20
    );
}
