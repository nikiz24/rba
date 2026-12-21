use crate::{Result, exit_code, manageable, raw_output};
use serde_json::{Value, json};
use std::{
    io::{self, Read, Write},
    process::{Command, Stdio},
};

// Read typical events in one buffer. Drain oversized events without parsing
// arbitrary tool output or closing the pipe under the client.
fn event() -> Result<Value> {
    let mut input = io::stdin().lock();
    let mut data = Vec::new();
    input
        .by_ref()
        .take(EVENT_LIMIT as u64 + 1)
        .read_to_end(&mut data)?;
    if data.len() > EVENT_LIMIT {
        io::copy(&mut input, &mut io::sink())?;
        return Ok(Value::Null);
    }
    Ok(serde_json::from_slice(&data)?)
}

pub fn session() -> Result<()> {
    if let Some(message) = session_message(&event()?) {
        println!("{message}");
    }
    Ok(())
}

fn session_message(input: &Value) -> Option<String> {
    if input["hook_event_name"] == "SessionStart"
        && let Some(cwd) = input["cwd"].as_str()
    {
        let dir = std::path::Path::new(cwd);
        let cargo = dir.ancestors().any(|p| p.join("Cargo.toml").is_file());
        let mixed = crate::apps::mixed_root(dir, cargo);
        if !cargo && !mixed {
            return None;
        }
        let mut message = if mixed {
            String::from(
                "Mixed Rust app. Preview 'rba plan --apps --json' at the repo root. Keep app tests and CI. For disk events use 'rba observe --events-file FILE -- COMMAND' with a new temp path. See 'rba guard --help' for parallel builds.",
            )
        } else {
            String::from(
                "Honor Cargo scopes and CI. Try 'rba test --affected' or 'rba plan --json'. Avoid routine cargo clean. Review 'rba reuse --json'.",
            )
        };
        if let Ok(base) = crate::cache::root() {
            if let Ok(Some(parent)) = crate::share::configured(&base)
                && dir.starts_with(parent)
            {
                message.push_str(
                    "\nShared 'rba reuse --observed --json', 'rba consumers --json' (incomplete).",
                );
            }
            if let Some(hint) =
                crate::cache::disk_hint(&base, dir, input["session_id"].as_str(), true)
            {
                message.push('\n');
                message.push_str(&hint);
            }
        }
        return Some(message);
    }
    None
}

// Classify only literal words. The command we return always uses the
// original text, including whitespace and quotes. Never expand shell syntax.
fn literal_args(command: &str) -> Option<Vec<String>> {
    let text = command.trim_start_matches(' ').strip_prefix("cargo ")?;
    let mut args = Vec::new();
    let mut arg = String::new();
    let mut quote = None;
    let mut started = false;
    for ch in text.chars() {
        if ch == ' ' && quote.is_none() {
            if started {
                args.push(std::mem::take(&mut arg));
                started = false;
            }
            continue;
        }
        started = true;
        if matches!(ch, '"' | '\'') {
            quote = match quote {
                Some(q) if q == ch => None,
                None => Some(ch),
                _ => return None,
            };
        } else if ch.is_ascii_alphanumeric() || " _./=:+,-".contains(ch) {
            arg.push(ch);
        } else {
            return None;
        }
    }
    if started {
        args.push(arg);
    }
    quote.is_none().then_some(args)
}

// Keep a short list of literal prefixes, including the quoted project-relative
// library path used by native builds. Never evaluate or re-quote shell text.
fn wrap(command: &str, rtk: bool) -> Option<String> {
    let mut rest = command.trim_start_matches(' ');
    while let Some((word, tail)) = rest.split_once(' ') {
        let Some((name, value)) = word.split_once('=') else {
            break;
        };
        if !matches!(
            name,
            "CARGO_HOME"
                | "CARGO_NET_OFFLINE"
                | "CARGO_BUILD_JOBS"
                | "CARGO_INCREMENTAL"
                | "RUST_BACKTRACE"
                | "RUST_TEST_THREADS"
                | "RUSTFLAGS"
                | "CARGO_PROFILE_TEST_DEBUG"
                | "CARGO_PROFILE_DEV_DEBUG"
                | "LIBRARY_PATH"
                | "RBA_HOME"
                | "RBA_JOBS"
                | "RBA_MAX_GIB"
                | "RBA_MAX_MIB"
                | "RBA_MAX_AGE_DAYS"
                | "RBA_STRICT"
                | "RBA_MIN_FREE_MIB"
                | "RBA_AUTO_GC"
                | "RBA_TRACE"
        ) {
            return None;
        }
        let literal = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(value);
        let literal = literal.strip_prefix("$PWD/").unwrap_or(literal);
        if literal.is_empty()
            || !literal
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_./:+,-".contains(&b))
        {
            return None;
        }
        rest = tail.trim_start_matches(' ');
    }
    let cargo = if rtk {
        rest.strip_prefix("rtk ")?
    } else {
        rest
    };
    let words = literal_args(cargo)?;
    let args = words.iter().map(String::as_str).collect::<Vec<_>>();
    let prefix = &command[..command.len() - rest.len()];
    if rtk
        && matches!(
            args.first(),
            Some(&("check" | "build" | "clippy" | "test" | "run"))
        )
        && raw_output(&args)
    {
        // The proxy itself still honors explicit paths and Cargo config.
        return Some(format!("{prefix}rba {cargo}"));
    }
    manageable(&args).then(|| format!("{prefix}rba {rest}"))
}

// Observe only unambiguous builds. Never interpret paths or policies from
// inline shell assignments as instructions to read or write hook state.
fn notice(input: &Value) -> Option<String> {
    let cmd = input["tool_input"]["command"]
        .as_str()?
        .trim_start_matches(' ');
    let build = cmd
        .strip_prefix("rba rtk ")
        .or_else(|| cmd.strip_prefix("rba "))
        .unwrap_or(cmd);
    if build.starts_with("test --affected") && cmd.starts_with("rba test ") {
        let words = literal_args(&format!("cargo {build}"))?;
        if words.get(1)?.as_str() != "--affected" {
            return None;
        }
    } else {
        let words = literal_args(build)?;
        if !manageable(&words.iter().map(String::as_str).collect::<Vec<_>>()) {
            return None;
        }
    }
    let cwd = std::path::Path::new(input["cwd"].as_str()?);
    if !cwd.is_absolute() {
        return None;
    }
    crate::cache::disk_hint(
        &crate::cache::root().ok()?,
        cwd,
        input["session_id"].as_str(),
        false,
    )
}

fn append_notice(reply: &mut Value, input: &Value) {
    if input["hook_event_name"] == "PreToolUse"
        && input["tool_name"] == "Bash"
        && let Some(hint) = notice(input)
    {
        let output = &mut reply["hookSpecificOutput"];
        let combined = match output["additionalContext"].as_str() {
            Some(prior) if !prior.is_empty() => format!("{prior}\n{hint}"),
            _ => hint,
        };
        output["additionalContext"] = Value::String(combined);
    }
}

fn context_only(input: &Value) {
    if input["hook_event_name"] == "PreToolUse"
        && input["tool_name"] == "Bash"
        && let Some(hint) = notice(input)
    {
        println!(
            "{}",
            json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","additionalContext":hint}})
        );
    }
}

// Limit retained input on the global RTK path. Long shell scripts still
// reach RTK byte-for-byte, but do not need disk advice.
const EVENT_LIMIT: usize = 64 * 1024;

// Forward the original event bytes. Drain long requests concurrently with
// output to avoid filling both pipes if the child replies early.
fn rtk_reply(data: &[u8]) -> io::Result<std::process::Output> {
    let mut child = Command::new("rtk")
        .args(["hook", "codex"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    let mut pipe = child.stdin.take().unwrap();
    if data.len() <= 4096 {
        let _ = pipe.write_all(data);
        drop(pipe);
        child.wait_with_output()
    } else {
        std::thread::scope(|scope| {
            scope.spawn(move || {
                if pipe.write_all(data).is_ok() && data.len() > EVENT_LIMIT {
                    let _ = io::copy(&mut io::stdin().lock(), &mut pipe);
                }
            });
            child.wait_with_output()
        })
    }
}

pub fn rtk() -> Result<i32> {
    let mut data = Vec::new();
    io::stdin()
        .lock()
        .take(EVENT_LIMIT as u64 + 1)
        .read_to_end(&mut data)?;
    let output = rtk_reply(&data)?;
    if output.status.success()
        && !output.stdout.is_empty()
        && let Ok(mut reply) = serde_json::from_slice::<Value>(&output.stdout)
        && reply["hookSpecificOutput"]["permissionDecision"] == "allow"
        && let Some(cmd) = reply["hookSpecificOutput"]["updatedInput"]["command"].as_str()
        && let Some(wrapped) = wrap(cmd, true)
    {
        reply["hookSpecificOutput"]["updatedInput"]["command"] = json!(wrapped);
        if data.len() <= EVENT_LIMIT
            && let Ok(input) = serde_json::from_slice::<Value>(&data)
        {
            append_notice(&mut reply, &input);
        }
        println!("{reply}");
    } else if output.status.success() && output.stdout.is_empty() {
        // RTK can pass through an explicit RBA command. Add context only,
        // without granting permission or rewriting any part of the input.
        if data.len() <= EVENT_LIMIT
            && let Ok(input) = serde_json::from_slice::<Value>(&data)
        {
            context_only(&input);
        }
    } else {
        io::stdout().write_all(&output.stdout)?;
    }
    Ok(exit_code(output.status))
}

pub fn bash(client: &str) -> Result<()> {
    let mut input = event()?;
    let original = input["tool_input"]["command"].as_str().unwrap_or_default();
    if input["tool_name"] == "Bash"
        && input["hook_event_name"] == "PreToolUse"
        && let Some(wrapped) = wrap(original, false)
    {
        let mut reply = json!({"hookSpecificOutput":{"hookEventName":"PreToolUse"}});
        // Claude must run its own permission checks on the new command.
        if client == "codex" {
            reply["hookSpecificOutput"]["permissionDecision"] = json!("allow");
        }
        append_notice(&mut reply, &input);
        input["tool_input"]["command"] = json!(wrapped);
        reply["hookSpecificOutput"]["updatedInput"] = input["tool_input"].take();
        println!("{reply}");
    } else {
        context_only(&input);
    }
    Ok(())
}

pub fn gemini() -> Result<()> {
    let input = event()?;
    let shell = input["tool_name"] == "run_shell_command";
    let output = match input["hook_event_name"].as_str() {
        Some("SessionStart") => session_message(&input)
            .map(|message| json!({"hookEventName":"SessionStart","additionalContext":message})),
        Some("BeforeTool") if shell => input["tool_input"]["command"]
            .as_str()
            .and_then(|cmd| wrap(cmd, false))
            .map(|cmd| json!({"hookEventName":"BeforeTool","tool_input":{"command":cmd}})),
        Some("AfterTool")
            if shell
                && input["tool_input"]["dir_path"].is_null()
                && input["tool_input"]["directory"].is_null() =>
        {
            notice(&input).map(|hint| json!({"hookEventName":"AfterTool","additionalContext":hint}))
        }
        _ => None,
    };
    if let Some(output) = output {
        println!("{}", json!({"hookSpecificOutput":output}));
    } else {
        println!("{{}}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::wrap;

    #[test]
    fn preserve_literal_cargo_environment_on_both_routes() {
        for (rtk, cmd) in [
            (false, "cargo test --locked"),
            (true, "rtk cargo test --locked"),
        ] {
            let prefix = r#"CARGO_HOME=/tmp/test RBA_MAX_MIB=64 RBA_STRICT=1 RBA_MIN_FREE_MIB=8 LIBRARY_PATH="$PWD/target/native" "#;
            assert_eq!(
                wrap(&format!("{prefix}{cmd}"), rtk),
                Some(format!("{prefix}rba {cmd}"))
            );
        }
    }

    #[test]
    fn honor_requested_cargo_and_test_output() {
        for command in [
            "cargo check --message-format=json",
            "cargo check --message-format json --manifest-path Cargo.toml",
            "cargo test --no-run",
            "cargo test -p client -- --list",
            "cargo test -- --nocapture",
            "cargo test -- --no-capture",
            "cargo test -- --show-output",
            "cargo test -- --format=pretty",
            "cargo build --quiet",
            "cargo clippy -vv -- -D warnings",
        ] {
            assert_eq!(
                wrap(&format!("rtk {command}"), true),
                Some(format!("rba {command}"))
            );
        }
        for cmd in [
            "cargo test --workspace --all-features --locked",
            "cargo test --test smoke -- --exact run",
            "cargo clippy -- -D warnings",
        ] {
            assert_eq!(
                wrap(&format!("rtk {cmd}"), true),
                Some(format!("rba rtk {cmd}"))
            );
        }
    }

    #[test]
    fn preserve_literal_quotes_and_decline_shell_expansion() {
        for cmd in [
            r#"cargo test --features "one two""#,
            "cargo test --features='one,two'",
            r#"cargo test -- "my test" --exact"#,
        ] {
            assert_eq!(wrap(cmd, false), Some(format!("rba {cmd}")));
            assert_eq!(
                wrap(&format!("RUST_BACKTRACE=1 rtk {cmd}"), true),
                Some(format!("RUST_BACKTRACE=1 rba rtk {cmd}"))
            );
        }
        for cmd in [
            r#"cargo check --features "$FEATURES""#,
            r#"cargo check --features "$(other)""#,
            r#"cargo check --features "unfinished"#,
            r#"cargo check "--target-dir" "custom dir""#,
            r#"cargo test "--config=build.jobs=1""#,
            r#"cargo test --features "one" && other"#,
            "cargo test -- 'a|b'",
            "cargo test --features x\ngit status",
        ] {
            assert_eq!(wrap(cmd, false), None, "{cmd}");
        }
    }

    #[test]
    fn skip_compound_or_ambiguous_environment_commands() {
        for input in [
            "PATH=/tmp/bin rtk cargo test",
            "LIBRARY_PATH=$(other) rtk cargo test",
            "CARGO_HOME=a;other rtk cargo test",
            "RBA_MAX_GIB=1 rtk cargo test && true",
            "LIBRARY_PATH=/tmp rtk cargo test --target-dir custom",
            "RBA_JOBS=2 rtk git status",
            "RBA_JOBS=2 rba rtk cargo test",
        ] {
            assert_eq!(wrap(input, true), None);
        }
    }
}
