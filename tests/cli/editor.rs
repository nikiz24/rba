use super::*;

const VALID: &str = r#"include!(concat!(env!("OUT_DIR"), "/generated.rs"));
pub fn get() -> u32 { VALUE }
"#;

fn fixture(s: &Sandbox) -> PathBuf {
    let dir = s.0.join("trusted/app");
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname='editor'\nversion='0.1.0'\nedition='2021'\n",
    )
    .unwrap();
    fs::write(
        dir.join("build.rs"),
        r#"fn main() {
        let out=std::env::var("OUT_DIR").unwrap();
        std::fs::write(format!("{out}/generated.rs"), "pub const VALUE: u32 = 37;").unwrap();
        println!("cargo:rerun-if-changed=build.rs");
    }"#,
    )
    .unwrap();
    fs::write(dir.join("src/lib.rs"), VALID).unwrap();
    #[cfg(unix)]
    ok(&mut s.rba(&["share", "--root", "trusted"]));
    dir.canonicalize().unwrap()
}

fn settings(s: &Sandbox, args: &[&str]) -> Value {
    serde_json::from_slice(&ok(s.rba(&["ide"]).args(args)).stdout).unwrap()
}

fn check(s: &Sandbox, dir: &Path, command: &Value, expected: i32) -> Vec<Value> {
    let argv = command
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(argv.first(), Some(&"rba"));
    let result = s.rba(&argv[1..]).current_dir(dir).output().unwrap();
    assert_eq!(
        result.status.code(),
        Some(expected),
        "{}",
        text(&result.stderr)
    );
    // No status text or ANSI summaries may appear on a machine-readable stream.
    let messages = text(&result.stdout)
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(messages.last().unwrap()["reason"], "build-finished");
    messages
}

fn all_fresh(messages: &[Value]) {
    let artifacts = messages
        .iter()
        .filter(|m| m["reason"] == "compiler-artifact")
        .collect::<Vec<_>>();
    assert!(!artifacts.is_empty());
    for artifact in artifacts {
        assert_eq!(
            artifact["fresh"], true,
            "expected a fresh artifact for {} (kind={}, test={})",
            artifact["target"]["name"], artifact["target"]["kind"], artifact["profile"]["test"]
        );
    }
}

#[test]
fn generated_settings_keep_diagnostics_build_scripts_and_cli_in_sync() {
    let s = Sandbox::new();
    let vs = settings(&s, &[]);
    let lsp = settings(&s, &["--lsp"]);
    assert_eq!(vs, settings(&s, &["--vscode"]));
    assert_eq!(vs.as_object().unwrap().len(), 2);
    assert!(!s.0.join("cache").exists() && !s.0.join(".vscode").exists());
    let scripts = &lsp["cargo"]["buildScripts"]["overrideCommand"];
    let save = &lsp["check"]["overrideCommand"];
    assert_eq!(
        vs["rust-analyzer.cargo.buildScripts.overrideCommand"],
        *scripts
    );
    assert_eq!(vs["rust-analyzer.check.overrideCommand"], *save);
    let dir = fixture(&s);
    let cold = check(&s, &dir, scripts, 0);
    assert!(
        cold.iter()
            .any(|m| m["reason"] == "build-script-executed" && m["out_dir"].is_string())
    );
    all_fresh(&check(&s, &dir, save, 0));
    let file = dir.join("src/lib.rs");
    fs::write(&file, VALID.replace("u32", "bool")).unwrap();
    let bad = check(&s, &dir, save, 101);
    assert!(bad.iter().any(|m| m["message"]["code"]["code"] == "E0308"));
    fs::write(&file, VALID).unwrap();
    check(&s, &dir, save, 0);
    all_fresh(&check(
        &s,
        &dir,
        &json!([
            "rba",
            "cargo",
            "check",
            "--workspace",
            "--all-targets",
            "--message-format=json"
        ]),
        0,
    ));
    assert!(!dir.join("target/debug/deps").exists());
    assert!(!dir.join("target/debug/.cargo-build-lock").exists());
}

#[cfg(unix)]
#[path = "editor_lsp.rs"]
mod lsp;
