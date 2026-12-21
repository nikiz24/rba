use super::{alerts::deliver, *};

fn init(s: &Sandbox, client: &str) -> Command {
    let mut cmd = s.rba(&["init", "-g", client]);
    cmd.env("HOME", &s.0)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("COPILOT_HOME")
        .env_remove("XDG_CONFIG_HOME");
    cmd
}

#[test]
fn client_settings_are_opt_in_and_private() {
    for (client, path, event, tool, hook) in [
        (
            "--claude",
            ".claude/settings.json",
            "PreToolUse",
            "Bash",
            "rba hook claude",
        ),
        (
            "--gemini",
            ".gemini/settings.json",
            "BeforeTool",
            "run_shell_command",
            "rba hook gemini",
        ),
    ] {
        let s = Sandbox::new();
        let target = s.0.join(path);
        ok(init(&s, client).arg("--dry-run"));
        assert!(!target.parent().unwrap().exists());
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        let original = json!({"env":{"test":"keep-this-private"},"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"existing"}]}]}});
        fs::write(&target, original.to_string()).unwrap();
        let preview = ok(init(&s, client).arg("--dry-run"));
        assert!(!text(&preview.stdout).contains("keep-this-private"));
        assert_eq!(fs::read_to_string(&target).unwrap(), original.to_string());
        ok(&mut init(&s, client));
        let installed = fs::read(&target).unwrap();
        let settings: Value = serde_json::from_slice(&installed).unwrap();
        assert_eq!(settings["hooks"][event][0]["matcher"], tool);
        assert_eq!(settings["hooks"][event][0]["hooks"][0]["command"], hook);
        assert_eq!(
            settings["hooks"]["SessionStart"].as_array().unwrap().len(),
            2
        );
        if client == "--gemini" {
            assert_eq!(settings["hooks"]["AfterTool"][0]["matcher"], tool);
        }
        ok(&mut init(&s, client));
        ok(init(&s, client).args(["--uninstall", "--dry-run"]));
        assert_eq!(installed, fs::read(&target).unwrap());
        ok(init(&s, client).arg("--uninstall"));
        assert_eq!(
            original,
            serde_json::from_slice::<Value>(&fs::read(&target).unwrap()).unwrap()
        );
    }
}

#[test]
fn preserve_custom_settings_on_conflicts_or_invalid_input() {
    let s = Sandbox::new();
    let target = s.0.join("private/settings.json");
    fs::create_dir(target.parent().unwrap()).unwrap();
    for invalid in [
        "{// unsupported comment\n}",
        r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"command":"my-rtk-rewrite.sh"}]}]}}"#,
        r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"command":"rba hook claude","timeout":30}]}]}}"#,
        r#"{"hooks":{"PreToolUse":"oops"}}"#,
    ] {
        fs::write(&target, invalid).unwrap();
        let mut cmd = init(&s, "--claude");
        cmd.env("CLAUDE_CONFIG_DIR", target.parent().unwrap());
        assert!(!cmd.output().unwrap().status.success());
        assert_eq!(fs::read_to_string(&target).unwrap(), invalid);
    }
    assert!(
        !init(&s, "--claude")
            .arg("--codex")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        !init(&s, "--claude")
            .env("CLAUDE_CONFIG_DIR", "relative")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!s.0.join(".claude").exists());
}

#[test]
fn portable_instructions_restore_existing_bytes_and_protect_edits() {
    for (client, path) in [
        ("--copilot", ".copilot/copilot-instructions.md"),
        ("--opencode", ".config/opencode/AGENTS.md"),
    ] {
        let s = Sandbox::new();
        let target = s.0.join(path);
        let guide = text(&ok(&mut s.rba(&["instructions"])).stdout);
        assert!(guide.contains("rba plan --json") && guide.contains("rba storage --json"));
        ok(init(&s, client).arg("--dry-run"));
        assert!(!target.exists());
        ok(&mut init(&s, client));
        assert!(fs::read_to_string(&target).unwrap().contains(&guide));
        ok(init(&s, client).arg("--uninstall"));
        assert!(!target.exists());
        let existing = "# My rules\r\nMore rules without a newline";
        fs::write(&target, existing).unwrap();
        ok(&mut init(&s, client));
        let installed = fs::read_to_string(&target).unwrap();
        ok(&mut init(&s, client));
        assert_eq!(installed, fs::read_to_string(&target).unwrap());
        assert!(installed.starts_with(existing));
        ok(init(&s, client).arg("--uninstall"));
        assert_eq!(existing, fs::read_to_string(&target).unwrap());
        let edited = installed.replace("rba plan", "user edit");
        fs::write(&target, &edited).unwrap();
        assert!(
            !init(&s, client)
                .arg("--uninstall")
                .output()
                .unwrap()
                .status
                .success()
        );
        assert_eq!(edited, fs::read_to_string(&target).unwrap());
    }
}

#[test]
fn opencode_does_not_hide_inherited_claude_rules() {
    let s = Sandbox::new();
    fs::create_dir(s.0.join(".claude")).unwrap();
    fs::write(s.0.join(".claude/CLAUDE.md"), "keep").unwrap();
    assert!(!init(&s, "--opencode").output().unwrap().status.success());
    assert!(!s.0.join(".config").exists());
}

#[cfg(unix)]
#[test]
fn never_replace_symlinked_agent_files() {
    let s = Sandbox::new();
    let original = s.0.join("rules");
    fs::write(&original, "rules").unwrap();
    std::os::unix::fs::symlink(&original, s.0.join("copilot-instructions.md")).unwrap();
    let mut cmd = init(&s, "--copilot");
    cmd.env("COPILOT_HOME", &s.0);
    assert!(!cmd.output().unwrap().status.success());
    assert_eq!(fs::read_to_string(original).unwrap(), "rules");
}

#[test]
fn native_hooks_preserve_approval_and_run_the_requested_package() {
    let s = Sandbox::new();
    let root = s.workspace("project");
    for (client, event, tool, field) in [
        ("claude", "PreToolUse", "Bash", "updatedInput"),
        ("gemini", "BeforeTool", "run_shell_command", "tool_input"),
    ] {
        let mut cmd = s.rba(&["hook", client]);
        cmd.env("RBA_DISK_ALERTS", "off");
        let mut input = json!({"cwd":root,"tool_name":tool,"hook_event_name":event,"tool_input":{"command":"cargo test -p codec --locked","description":"keep","timeout":1234}});
        let out = deliver(&mut cmd, &input);
        let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
        let response = &reply["hookSpecificOutput"];
        assert_eq!(response["hookEventName"], event);
        assert!(reply.get("decision").is_none());
        assert!(response.get("permissionDecision").is_none());
        let adjusted = &response[field];
        assert_eq!(adjusted["command"], "rba cargo test -p codec --locked");
        if client == "claude" {
            assert_eq!(adjusted["description"], "keep");
            assert_eq!(adjusted["timeout"], 1234);
        } else {
            assert_eq!(adjusted.as_object().unwrap().len(), 1);
        }
        let args: Vec<_> = adjusted["command"]
            .as_str()
            .unwrap()
            .split(' ')
            .skip(1)
            .collect();
        let test = ok(s.rba(&args).current_dir(&root));
        assert!(text(&test.stdout).contains("codec_case"));
        assert!(!text(&test.stdout).contains("service_case"));
        for command in [
            "cargo test && echo ok",
            "cargo test --target-dir mine",
            "rba cargo test",
            "pwd",
        ] {
            input["tool_input"]["command"] = json!(command);
            let out = deliver(&mut cmd, &input);
            assert!(out.stdout.is_empty() || text(&out.stdout).trim() == "{}");
        }
        input["tool_input"]["command"] = json!("cargo check");
        input["tool_input"]["description"] = json!("a".repeat(110_000));
        let out = deliver(&mut cmd, &input);
        assert!(out.stdout.is_empty() || text(&out.stdout).trim() == "{}");
    }
}

#[test]
fn notices_on_wrapped_commands_never_rewrite_or_grant_approval() {
    let s = Sandbox::new();
    let root = s.workspace("alerts");
    for (client, event, tool) in [
        ("claude", "PreToolUse", "Bash"),
        ("codex", "PreToolUse", "Bash"),
        ("gemini", "AfterTool", "run_shell_command"),
    ] {
        let input = json!({"cwd":root,"hook_event_name":event,"tool_name":tool,
            "tool_input":{"command":"rba cargo test","description":"keep"}});
        let output = deliver(
            s.rba(&["hook", client]).env("RBA_DISK_ALERTS", "always"),
            &input,
        );
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        let hint = reply["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(hint.contains("Disk"));
        assert_eq!(
            reply,
            json!({"hookSpecificOutput":{"hookEventName":event,"additionalContext":hint}})
        );
    }
}

#[test]
fn gemini_sends_context_only_for_project_start_and_relevant_builds() {
    let s = Sandbox::new();
    let mut cmd = s.rba(&["hook", "gemini"]);
    cmd.env("RBA_MIN_FREE_MIB", "1000000000");
    let send = |cmd: &mut Command, event: Value| -> Value {
        serde_json::from_slice(&deliver(cmd, &event).stdout).unwrap()
    };
    let start = json!({"cwd":s.0,"hook_event_name":"SessionStart","session_id":"abc"});
    assert_eq!(send(&mut cmd, start.clone()), json!({}));
    fs::write(s.0.join("Cargo.toml"), "").unwrap();
    let message = send(&mut cmd, start);
    assert!(
        message["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("rba plan")
    );
    let mut after = json!({"cwd":s.0,"hook_event_name":"AfterTool","tool_name":"run_shell_command","tool_input":{"command":"rba cargo check"},"session_id":"def"});
    let result = send(&mut cmd, after.clone());
    assert!(
        result["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("Disk critical")
    );
    assert!(result["hookSpecificOutput"].get("tool_input").is_none());
    after["tool_input"]["command"] = json!("pwd");
    assert_eq!(send(&mut cmd, after), json!({}));
}
