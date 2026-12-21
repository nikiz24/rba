use super::*;

fn event(s: &Sandbox, session: &str, command: &str) -> Value {
    json!({"session_id":session,"hook_event_name":"PreToolUse","tool_name":"Bash",
        "cwd":s.0,"permission_mode":"default","tool_input":{"command":command}})
}

pub(super) fn deliver(cmd: &mut Command, input: &Value) -> Output {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(child.stdin.take().unwrap(), input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", text(&output.stderr));
    output
}

fn hook(cmd: &mut Command, input: &Value) -> Value {
    let out = deliver(cmd, input);
    if out.stdout.is_empty() {
        return Value::Null;
    }
    let mut reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    reply["hookSpecificOutput"].take()
}

#[test]
fn changes_are_reported_once_per_session_and_do_not_touch_the_build() {
    let s = Sandbox::new();
    let mut command = s.rba(&["hook", "codex"]);
    command
        .env("PATH", "")
        .env("RBA_MIN_FREE_MIB", "1000000000");
    let a = event(&s, "session-A-private", "cargo check --message-format=json");
    let b = event(&s, "session-B-private", "rba test --affected");
    let output = hook(&mut command, &a);
    assert_eq!(
        output["updatedInput"]["command"],
        "rba cargo check --message-format=json"
    );
    assert!(
        output["additionalContext"]
            .as_str()
            .unwrap()
            .contains("Disk critical")
    );
    let path = s.0.join("cache/v1/active-alerts-v1");
    let notice = fs::read_to_string(&path).unwrap();
    assert!(!notice.contains("session-A-private") && !notice.contains("cargo"));
    let repeated = hook(&mut command, &a);
    assert_eq!(repeated["updatedInput"], output["updatedInput"]);
    assert!(repeated.get("additionalContext").is_none());
    assert_eq!(fs::read_to_string(&path).unwrap(), notice);
    let explicit = hook(&mut command, &b);
    // Parallel builds can change the free MiB between these two events.
    // Both sessions must receive the same warning, location and advice.
    for message in [&output, &explicit] {
        let hint = message["additionalContext"].as_str().unwrap();
        let (free, advice) = hint
            .strip_prefix("Disk critical (cache ")
            .unwrap()
            .split_once(" MiB free). ")
            .unwrap();
        assert!(free.parse::<u64>().is_ok());
        assert_eq!(advice, "Refresh 'rba storage --json'.");
    }
    assert!(explicit.get("updatedInput").is_none());
    assert!(explicit.get("permissionDecision").is_none());
    assert!(hook(&mut command, &b).is_null());
    command.env_remove("RBA_MIN_FREE_MIB");
    let current: Value =
        serde_json::from_slice(&ok(&mut s.rba(&["storage", "--json"])).stdout).unwrap();
    if current["pressure"] == "ok" {
        assert_eq!(
            hook(&mut command, &a)["additionalContext"],
            "Disk pressure cleared."
        );
        assert!(hook(&mut command, &a).get("additionalContext").is_none());
        assert_eq!(
            hook(&mut command, &b)["additionalContext"],
            "Disk pressure cleared."
        );
        assert!(!path.exists());
    }
    assert!(!s.0.join("target").exists());
}

#[test]
fn startup_and_build_share_a_warning_without_granting_cleanup() {
    let s = Sandbox::new();
    let root = s.workspace("pressure");
    let session = "session-start";
    let mut start = s.rba(&["hook", "session"]);
    start.env("RBA_MIN_FREE_MIB", "1000000000");
    let input = json!({"session_id":session,"hook_event_name":"SessionStart","cwd":root});
    let out = deliver(&mut start, &input);
    assert!(text(&out.stdout).contains("Disk critical"));
    assert!(!text(&out.stdout).contains("--apply"));
    let mut cmd = s.rba(&["hook", "codex"]);
    cmd.env("RBA_MIN_FREE_MIB", "1000000000");
    let mut build = event(&s, session, "cargo test --workspace --locked");
    build["cwd"] = json!(root);
    let reply = hook(&mut cmd, &build);
    assert!(reply.get("additionalContext").is_none());
    assert_eq!(
        reply["updatedInput"]["command"],
        "rba cargo test --workspace --locked"
    );
    assert!(!root.join("target").exists());
}

#[test]
fn persistent_overrides_never_change_gc_or_build_guard() {
    let s = Sandbox::new();
    let dir = s.workspace("configured");
    let cfg =
        || serde_json::from_slice::<Value>(&ok(&mut s.rba(&["storage", "--json"])).stdout).unwrap();
    ok(&mut s.rba(&[
        "storage",
        "--strict",
        "--max-mib",
        "77",
        "--min-free-mib",
        "1",
    ]));
    let limits = s.0.join("cache/v1/storage.json");
    let before = fs::read(&limits).unwrap();
    let input = event(&s, "example", "cargo check");
    let mut cmd = s.rba(&["hook", "codex"]);
    assert_eq!(cfg()["alerts"], "auto");
    ok(&mut s.rba(&["storage", "--alerts", "always"]));
    assert_eq!(cfg()["alerts"], "always");
    for _ in 0..2 {
        assert!(
            hook(&mut cmd, &input)["additionalContext"]
                .as_str()
                .unwrap()
                .contains("Disk ")
        );
    }
    assert!(!s.0.join("cache/v1/active-alerts-v1").exists());
    ok(&mut s.rba(&["storage", "--alerts", "off"]));
    cmd.env("RBA_MIN_FREE_MIB", "1000000000");
    let reply = hook(&mut cmd, &input);
    assert!(reply.get("additionalContext").is_none());
    assert_eq!(reply["updatedInput"]["command"], "rba cargo check");
    let blocked = s
        .rba(&["cargo", "check"])
        .env("RBA_MIN_FREE_MIB", "1000000000")
        .current_dir(dir)
        .output()
        .unwrap();
    assert_eq!(blocked.status.code(), Some(2));
    assert!(text(&blocked.stderr).contains("low disk space"));
    assert!(hook(cmd.env("RBA_DISK_ALERTS", "always"), &input)["additionalContext"].is_string());
    assert_eq!(cfg()["alerts"], "off");
    assert_eq!(
        s.rba(&["storage", "--alerts", "invalid"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(2)
    );
    assert_eq!(cfg()["alerts"], "off");
    ok(&mut s.rba(&["storage", "--alerts", "auto"]));
    assert!(!s.0.join("cache/v1/disk-alerts").exists());
    assert_eq!(fs::read(limits).unwrap(), before);
}

#[test]
fn unrelated_tools_and_ambiguous_paths_get_no_disk_context() {
    let s = Sandbox::new();
    let mut command = s.rba(&["hook", "codex"]);
    command.env("RBA_DISK_ALERTS", "always");
    for cmd in [
        "git status",
        "cargo test && cargo run",
        "cargo clean",
        "cargo test --target-dir x",
        "rba storage --json",
        "rba test --affected && echo ok",
        "rba bypass cargo test",
        "cargo check --help",
        "rba cargo fetch",
    ] {
        let input = event(&s, "neutral", cmd);
        assert!(hook(&mut command, &input).is_null(), "{cmd}");
    }
    let mut input = event(&s, "neutral", "cargo check");
    input["tool_name"] = json!("Read");
    assert!(hook(&mut command, &input).is_null());
    assert!(!s.0.join("cache").exists());
}

#[cfg(unix)]
#[test]
fn rtk_context_is_preserved_and_denials_are_passed_through() {
    use std::os::unix::fs::PermissionsExt;
    let s = Sandbox::new();
    let mock = s.0.join("rtk");
    fs::write(
        &mock,
        "#!/bin/sh\n/bin/cat > received\nprintf '%s' \"$REPLY\"\n",
    )
    .unwrap();
    fs::set_permissions(mock, fs::Permissions::from_mode(0o700)).unwrap();
    let mut cmd = s.rba(&["hook", "codex", "--rtk"]);
    cmd.env("PATH", &s.0).env("RBA_DISK_ALERTS", "always");
    let input = event(&s, "rtk", "cargo test -- --list");
    let mut rtk = json!({"hookSpecificOutput":{"hookEventName":"PreToolUse",
        "permissionDecision":"deny","additionalContext":"original","updatedInput":{"command":"rtk cargo test -- --list"}}});
    assert_eq!(
        deliver(cmd.env("REPLY", rtk.to_string()), &input).stdout,
        rtk.to_string().as_bytes()
    );
    rtk["hookSpecificOutput"]["permissionDecision"] = json!("allow");
    let reply = hook(cmd.env("REPLY", rtk.to_string()), &input);
    assert_eq!(reply["updatedInput"]["command"], "rba cargo test -- --list");
    assert!(
        reply["additionalContext"]
            .as_str()
            .unwrap()
            .starts_with("original\nDisk ")
    );
    let explicit = event(&s, "rtk", "rba cargo test");
    let reply = hook(cmd.env("REPLY", ""), &explicit);
    assert!(reply["additionalContext"].is_string());
    assert!(reply.get("updatedInput").is_none() && reply.get("permissionDecision").is_none());
    let large = event(&s, "rtk", &"x".repeat(160_000));
    assert!(hook(&mut cmd, &large).is_null());
    assert_eq!(
        fs::read(s.0.join("received")).unwrap(),
        serde_json::to_vec(&large).unwrap()
    );
}

#[cfg(unix)]
#[test]
fn a_bad_alert_marker_cannot_change_a_cargo_decision_or_follow_a_link() {
    let s = Sandbox::new();
    let cache = s.0.join("cache/v1");
    fs::create_dir_all(&cache).unwrap();
    let file = s.0.join("precious");
    fs::write(&file, "keep").unwrap();
    std::os::unix::fs::symlink(&file, cache.join("active-alerts-v1")).unwrap();
    let reply = hook(
        s.rba(&["hook", "codex"])
            .env("RBA_MIN_FREE_MIB", "1000000000"),
        &event(&s, "s", "cargo test"),
    );
    assert_eq!(reply["updatedInput"]["command"], "rba cargo test");
    assert!(
        reply["additionalContext"]
            .as_str()
            .unwrap()
            .contains("Disk critical")
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "keep");
}

#[test]
fn warning_state_is_bounded_even_after_many_sessions() {
    let s = Sandbox::new();
    let mut cmd = s.rba(&["hook", "codex"]);
    cmd.env("RBA_MIN_FREE_MIB", "1000000000");
    for i in 0..40 {
        let reply = hook(&mut cmd, &event(&s, &format!("session-{i}"), "cargo test"));
        assert!(reply["additionalContext"].is_string());
    }
    let state = fs::read(s.0.join("cache/v1/active-alerts-v1")).unwrap();
    let entries: Vec<(String, String)> = serde_json::from_slice(&state).unwrap();
    assert_eq!(entries.len(), 32);
    assert!(state.len() < 2048);
}
