use super::*;

fn repo(s: &Sandbox) {
    for dir in [
        "core/target",
        "apps/ios/Reader.xcodeproj",
        "apps/ios/build",
        "apps/android/app/build",
        "apps/web/node_modules/ignore",
        "apps/web/dist",
        "apps/web/src",
        "apps/desktop/src-tauri",
    ] {
        fs::create_dir_all(s.0.join(dir)).unwrap();
    }
    for file in [
        "core/Cargo.toml",
        "apps/android/settings.gradle.kts",
        "apps/desktop/src-tauri/tauri.conf.json",
        "apps/web/node_modules/ignore/Cargo.toml",
    ] {
        fs::write(s.0.join(file), "").unwrap();
    }
    for path in [
        "core/target/a",
        "apps/ios/build/b",
        "apps/android/app/build/c",
        "apps/web/dist/d",
    ] {
        fs::write(s.0.join(path), b"1234").unwrap();
    }
    fs::write(
        s.0.join("apps/web/package.json"),
        r#"{"scripts":{"test":"touch DANGER","build":"sensitive-value","publish":"private"}}"#,
    )
    .unwrap();
}

fn json_out(cmd: &mut Command) -> Value {
    serde_json::from_slice(&ok(cmd).stdout).unwrap()
}

fn explicit(s: &Sandbox, paths: Value) -> Value {
    fs::write(s.0.join("input.json"), paths.to_string()).unwrap();
    json_out(
        s.rba(&["plan", "--apps", "--changes-json", "input.json", "--json"])
            .env("PATH", ""),
    )
}

#[test]
fn mixed_repo_orders_platform_checks_and_never_skips_a_consumer() {
    let s = Sandbox::new();
    repo(&s);
    let plan = explicit(&s, json!(["apps/web/src/a.ts"]));
    assert_eq!(plan["scope"], "apps");
    assert_eq!(plan["preview_only"], true);
    assert_eq!(plan["preserve_ci"], true);
    assert_eq!(plan["complete"], true);
    assert_eq!(plan["discovery"]["components"], 5, "{plan}");
    let apps = plan["components"].as_array().unwrap();
    assert_eq!(apps[0]["kind"], "web");
    assert_eq!(apps[0]["checks"], json!(["test", "build"]));
    assert_eq!(apps[0]["priority"], "first");
    assert!(apps[1..].iter().all(|a| a["priority"] == "follow_up"));
    assert!(!plan.to_string().contains("sensitive-value"));
    assert!(!s.0.join("DANGER").exists() && !s.0.join("cache").exists());
    for (path, platform) in [
        ("apps/ios/Bridge.swift", "ios"),
        ("apps/android/Bridge.kt", "android"),
    ] {
        let plan = explicit(&s, json!([path]));
        assert_eq!(plan["components"][0]["kind"], platform);
    }
    for inputs in [
        json!(["core/src/lib.rs"]),
        json!(["api.udl"]),
        json!(["apps/web/src/a.ts", "Cargo.lock"]),
        json!(["unclassified/a.ts"]),
        json!(["../bad"]),
        json!([]),
    ] {
        let plan = explicit(&s, inputs);
        assert!(plan["broad_reason"].is_string());
        assert!(
            plan["components"]
                .as_array()
                .unwrap()
                .iter()
                .all(|v| v["priority"] == "first")
        );
    }
    assert_eq!(
        s.rba(&["test", "--affected", "--apps"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn app_plan_accepts_git_baselines_without_cargo_at_repo_root() {
    let s = Sandbox::new();
    repo(&s);
    ok(s.cmd("git").args(["init", "-q"]));
    ok(s.cmd("git").args(["add", "."]));
    commit(&s, &s.0);
    fs::write(s.0.join("apps/web/src/component.ts"), "export {}").unwrap();
    let plan = json_out(&mut s.rba(&["plan", "--apps", "--base", "HEAD", "--json"]));
    assert_eq!(plan["change_source"], "git");
    assert_eq!(plan["components"][0]["kind"], "web", "{plan}");
    assert_eq!(plan["components"][1]["priority"], "follow_up");
    fs::write(s.0.join("core/Cargo.toml"), "modified").unwrap();
    let plan = json_out(&mut s.rba(&["plan", "--apps", "--json"]));
    assert_eq!(plan["broad_reason"], "rust_or_shared_input");
    assert!(!s.0.join("core/Cargo.lock").exists());
}

#[test]
fn outputs_are_informational_and_never_become_gc_candidates() {
    let s = Sandbox::new();
    repo(&s);
    let status = json_out(
        s.rba(&["status", "--apps", "--json", "--path", "apps/web/dist"])
            .env("PATH", ""),
    );
    assert_eq!(status["read_only"].as_array().unwrap().len(), 5, "{status}");
    assert_eq!(status["usage"]["logical_bytes"], 16);
    assert_eq!(status["managed_bytes"], 0);
    assert!(status["entries"].as_array().unwrap().is_empty());
    let gc = s.rba(&["gc", "--apps", "--apply"]).output().unwrap();
    assert_eq!(gc.status.code(), Some(2));
    assert!(!s.0.join("cache").exists());
    assert!(s.0.join("apps/web/dist/d").exists());
    let snapshot = json_out(&mut s.rba(&["storage", "--json"]));
    assert!(snapshot.get("discovery").is_none());
    let out = ok(&mut s.rba(&["observe", "--apps", "--json", "--", RBA, "--version"]));
    let event: Value = serde_json::from_str(text(&out.stderr).lines().last().unwrap()).unwrap();
    assert_eq!(event["discovery"]["output_directories"], 5);
    assert_eq!(event["complete"], true);
}

#[cfg(unix)]
#[test]
fn symlink_outputs_are_excluded_and_guard_exposes_unknowns() {
    use std::os::unix::fs::symlink;
    let s = Sandbox::new();
    repo(&s);
    fs::create_dir(s.0.join("private")).unwrap();
    fs::write(s.0.join("private/file"), "keep").unwrap();
    symlink(s.0.join("private"), s.0.join("apps/web/.next")).unwrap();
    let status = json_out(&mut s.rba(&["status", "--apps", "--json"]));
    assert_eq!(status["complete"], false);
    assert!(!status.to_string().contains("private/file"));
    let mut cmd = s.rba(&["guard", "--apps", "--peak-mib", "1", "--json", "--dry-run"]);
    let output = cmd.output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let detail: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(detail["can_start"].is_null());
    assert!(!s.0.join("cache").exists());
}

#[test]
fn capped_discovery_keeps_a_broad_plan() {
    let s = Sandbox::new();
    repo(&s);
    for i in 0..105 {
        fs::create_dir(s.0.join(format!("zz{i}"))).unwrap();
    }
    let report = explicit(&s, json!(["apps/web/src/app.ts"]));
    assert_eq!(report["complete"], false);
    assert_eq!(report["broad_reason"], "incomplete_discovery");
    assert_eq!(report["discovery"]["truncated"], true);
    assert_eq!(report["discovery"]["directories_checked"], 96);
}

#[test]
fn session_offers_the_app_plan_only_with_rust_and_an_app_marker() {
    let s = Sandbox::new();
    let event = json!({"hook_event_name":"SessionStart","cwd":s.0});
    let hint = || {
        let mut child = s
            .rba(&["hook", "session"])
            .env("PATH", "")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(event.to_string().as_bytes())
            .unwrap();
        text(&child.wait_with_output().unwrap().stdout)
    };
    fs::write(s.0.join("package.json"), "{}").unwrap();
    assert!(hint().is_empty());
    repo(&s);
    let mixed = hint();
    assert!(mixed.contains("plan --apps --json"));
    assert!(mixed.contains("observe --events-file"));
    assert!(!s.0.join("cache").exists());
}
