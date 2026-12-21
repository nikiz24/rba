//! Only edit the selected user's integration. Never echo unrelated settings.
use crate::Result;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

const PREVIOUS_INSTRUCTIONS: &str = "For Rust work, if rba is installed, use 'rba cargo' for check, build, test, clippy and run. Preserve explicit flags, test scope and CI commands. For local iteration, inspect 'rba plan --json' or run 'rba test --affected'. Look for existing helpers with 'rba reuse --find NAME --json' before adding one. Check 'rba storage --json' under disk pressure. Preview with 'rba gc --json' and ask before applying cleanup. Avoid routine cargo clean.";
const GUARD_INSTRUCTIONS: &str = "For Rust work, use 'rba cargo' for check, build, test, clippy and run when installed. Preserve flags, test scope and CI. For local edits, preview 'rba plan --json' or run 'rba test --affected'. Find helpers with 'rba reuse --nested --find NAME --json'. Under disk pressure check 'rba storage --json'. For long mobile or web builds use 'rba observe --json -- COMMAND' or 'rba guard --help' for coordinated budgets. Preview 'rba gc --json', ask before cleanup and recheck actual free space. Avoid routine cargo clean.";
const APPS_INSTRUCTIONS: &str = "For Rust work, use 'rba cargo' for check, build, test, clippy and run when installed. Preserve flags, test scope and CI. For local edits, preview 'rba plan --json' or run 'rba test --affected'. Find helpers with 'rba reuse --nested --find NAME --json'. Under disk pressure check 'rba storage --json'. In mixed apps preview 'rba plan --apps --json'. For long builds try 'rba observe --json -- COMMAND' or 'rba guard --peak-mib N --dry-run --json' with an estimated peak. Preview 'rba gc --json', ask before cleanup and recheck actual free space. Avoid routine cargo clean.";
pub const INSTRUCTIONS: &str = "For Rust work, use 'rba cargo' for check, build, test, clippy and run when installed. Preserve flags, test scope and CI. For local edits, preview 'rba plan --json' or run 'rba test --affected'. Find helpers with 'rba reuse --nested --find NAME --json'. Under disk pressure check 'rba storage --json'. In mixed apps preview 'rba plan --apps --json'. For disk events use 'rba observe --events-file FILE -- COMMAND' with a new temporary path per run. Preview a build budget with 'rba guard --peak-mib N --dry-run --json'. Preview 'rba gc --json', ask before cleanup and recheck actual free space. Avoid routine cargo clean.";

const USAGE: &str =
    "usage: rba init -g <--codex|--claude|--gemini|--copilot|--opencode> [--dry-run] [--uninstall]";
const RTK: &str = "rtk hook codex";
const CHAIN: &str = "rba hook codex --rtk";
const SINGLE: &str = "rba hook codex";
const SESSION: &str = "rba hook session";

fn codex(config: &mut Value, remove: bool) -> Result<()> {
    if !config.is_object() {
        return Err("expected a hooks.json object".into());
    }
    if config.get("hooks").is_none() {
        if remove {
            return Ok(());
        }
        config["hooks"] = json!({});
    }
    let hooks = config["hooks"]
        .as_object_mut()
        .ok_or("expected hooks object")?;
    for (event, command) in [("PreToolUse", SINGLE), ("SessionStart", SESSION)] {
        if remove && !hooks.contains_key(event) {
            continue;
        }
        let groups = hooks
            .entry(event)
            .or_insert(json!([]))
            .as_array_mut()
            .ok_or("invalid hook groups")?;
        if event == "PreToolUse" {
            // Re-running RTK's installer can append its default hook after
            // the existing chain. Only consolidate exact, standalone groups.
            let standard = |name: &str| {
                json!({
                    "matcher":"Bash","hooks":[{"type":"command","command":name}]
                })
            };
            let chain = standard(CHAIN);
            let default_rtk = standard(RTK);
            if groups.contains(&chain) {
                groups.retain(|g| g != &default_rtk);
            } else if !remove && groups.contains(&default_rtk) {
                // RBA was installed first. Let the RTK group become the chain.
                let standalone = standard(SINGLE);
                groups.retain(|g| g != &standalone);
            }
        }
        if remove && event == "PreToolUse" {
            let has = |name: &str| {
                groups.iter().any(|g| {
                    g["hooks"].as_array().is_some_and(|handlers| {
                        handlers
                            .iter()
                            .any(|h| h["type"] == "command" && h["command"] == name)
                    })
                })
            };
            if has(CHAIN) && has(RTK) {
                return Err("ambiguous hook configuration, leaving original unchanged".into());
            }
        }
        let mut found = false;
        let mut emptied = Vec::new();
        for (index, group) in groups.iter_mut().enumerate() {
            let bash = matches!(group["matcher"].as_str(), Some("Bash" | "^Bash$"));
            let handlers = group["hooks"]
                .as_array_mut()
                .ok_or("invalid hook handlers")?;
            for handler in handlers.iter_mut() {
                if handler["type"] != "command" {
                    continue;
                }
                let value = handler["command"].as_str().unwrap_or_default();
                if event == "PreToolUse" && value == RTK && remove {
                    continue;
                }
                if value == command || (event == "PreToolUse" && matches!(value, RTK | CHAIN)) {
                    if found || (event == "PreToolUse" && !bash) {
                        return Err(
                            "ambiguous hook configuration, leaving original unchanged".into()
                        );
                    }
                    found = true;
                    if value == RTK && !remove {
                        handler["command"] = json!(CHAIN);
                    } else if value == CHAIN && remove {
                        handler["command"] = json!(RTK);
                    }
                } else if event == "PreToolUse" && value.contains(RTK) && !remove {
                    return Err("custom RTK command found, cannot safely chain".into());
                }
            }
            if remove && !handlers.is_empty() {
                handlers.retain(|h| h["type"] != "command" || h["command"] != command);
                if handlers.is_empty() {
                    emptied.push(index);
                }
            }
        }
        if remove {
            let removed = !emptied.is_empty();
            for index in emptied.into_iter().rev() {
                groups.remove(index);
            }
            if removed && groups.is_empty() {
                hooks.remove(event);
            }
        } else if !found {
            let mut group = json!({"hooks": [{"type": "command", "command": command}]});
            if event == "PreToolUse" {
                group["matcher"] = json!("Bash");
            }
            groups.push(group);
        }
    }
    Ok(())
}

fn settings(config: &mut Value, client: &str, remove: bool) -> Result<()> {
    let specs: &[(&str, &str, &str)] = match client {
        "--claude" => &[
            ("PreToolUse", "Bash", "rba hook claude"),
            ("SessionStart", "", SESSION),
        ],
        "--gemini" => &[
            ("BeforeTool", "run_shell_command", "rba hook gemini"),
            ("AfterTool", "run_shell_command", "rba hook gemini"),
            ("SessionStart", "", "rba hook gemini"),
        ],
        _ => return codex(config, remove),
    };
    let root = config.as_object_mut().ok_or("expected a settings object")?;
    if remove && !root.contains_key("hooks") {
        return Ok(());
    }
    let hooks = root
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("expected hooks object")?;
    let mut removed = false;
    for &(event, matcher, command) in specs {
        if remove && !hooks.contains_key(event) {
            continue;
        }
        let groups = hooks
            .entry(event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or("expected hook groups")?;
        let mut group = json!({"hooks":[{"type":"command","command":command}]});
        if !matcher.is_empty() {
            group["matcher"] = json!(matcher);
        }
        let mut found = None;
        for (i, g) in groups.iter().enumerate() {
            if g == &group && found.is_none() {
                found = Some(i);
                continue;
            }
            for h in g["hooks"].as_array().ok_or("invalid hook handlers")? {
                let cmd = h["command"].as_str().unwrap_or_default();
                if cmd.contains("rba hook ")
                    || (!remove
                        && matches!(event, "PreToolUse" | "BeforeTool")
                        && (cmd.contains("rtk hook") || cmd.contains("rtk-rewrite")))
                {
                    return Err("conflicting hook, leaving settings unchanged. Review existing hooks or use 'rba instructions'".into());
                }
            }
        }
        if remove {
            if let Some(i) = found {
                groups.remove(i);
                removed = true;
                if groups.is_empty() {
                    hooks.remove(event);
                }
            }
        } else if found.is_none() {
            groups.push(group);
        }
    }
    if removed && hooks.is_empty() {
        root.remove("hooks");
    }
    Ok(())
}

fn instructions(old: &str, remove: bool) -> Result<String> {
    const BEGIN: &str = "<!-- rba:begin -->";
    const END: &str = "<!-- rba:end -->";
    let block = format!("{BEGIN}\n{INSTRUCTIONS}\n{END}\n");
    if old.contains(BEGIN) || old.contains(END) {
        let prefix = if old.starts_with(BEGIN) { "" } else { "\n\n" };
        let current = format!("{prefix}{block}");
        let owned = [
            INSTRUCTIONS,
            APPS_INSTRUCTIONS,
            GUARD_INSTRUCTIONS,
            PREVIOUS_INSTRUCTIONS,
        ]
        .into_iter()
        .map(|text| format!("{prefix}{BEGIN}\n{text}\n{END}\n"))
        .find(|block| old.contains(block))
        .filter(|_| old.matches(BEGIN).count() == 1 && old.matches(END).count() == 1);
        let Some(owned) = owned else {
            return Err("modified or ambiguous RBA instructions, leaving file unchanged".into());
        };
        return Ok(old.replacen(&owned, if remove { "" } else { &current }, 1));
    } else if !remove {
        return Ok(if old.is_empty() {
            block
        } else {
            format!("{old}\n\n{block}")
        });
    }
    Ok(old.to_owned())
}

fn target(client: &str) -> Result<PathBuf> {
    let home = |name: &str, default: &str| -> Result<PathBuf> {
        env::var_os(name)
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|dir| PathBuf::from(dir).join(default)))
            .ok_or_else(|| "no user home".into())
    };
    Ok(match client {
        "--codex" => home("CODEX_HOME", ".codex")?.join("hooks.json"),
        "--claude" => home("CLAUDE_CONFIG_DIR", ".claude")?.join("settings.json"),
        "--gemini" => {
            PathBuf::from(env::var_os("HOME").ok_or("no user home")?).join(".gemini/settings.json")
        }
        "--copilot" => home("COPILOT_HOME", ".copilot")?.join("copilot-instructions.md"),
        "--opencode" => home("XDG_CONFIG_HOME", ".config")?.join("opencode/AGENTS.md"),
        _ => return Err(USAGE.into()),
    })
}

fn read(target: &Path) -> Result<Option<Vec<u8>>> {
    match target.symlink_metadata() {
        Ok(meta) if meta.is_file() => Ok(Some(fs::read(target)?)),
        Ok(_) => Err("expected a regular file, refusing to replace symlinks or directories".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn save(target: &Path, original: Option<Vec<u8>>, updated: &str) -> Result<()> {
    let home = target.parent().unwrap();
    if updated.is_empty() {
        if original != read(target)? {
            return Err("instructions changed during update".into());
        }
        fs::remove_file(target)?;
        return Ok(());
    }
    fs::create_dir_all(home)?;
    let tmp = home.join(format!(".rba-hooks-{}.tmp", std::process::id()));
    let mut options = fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    let result = (|| -> Result<()> {
        file.write_all(updated.as_bytes())?;
        file.sync_all()?;
        if original != read(target)? {
            return Err("configuration changed during update".into());
        }
        fs::rename(&tmp, target)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

pub fn init(flags: &[&str]) -> Result<()> {
    let mut client = None;
    let (mut global, mut remove, mut dry) = (false, false, false);
    for &arg in flags {
        match arg {
            "-g" | "--global" if !global => global = true,
            "--uninstall" if !remove => remove = true,
            "--dry-run" if !dry => dry = true,
            _ if client.is_none() => client = Some(arg),
            _ => return Err(USAGE.into()),
        }
    }
    let client = client.filter(|_| global).ok_or(USAGE)?;
    let target = target(client)?;
    if !target.is_absolute() {
        return Err("expected absolute configuration directory".into());
    }
    let original = read(&target)?;
    // OpenCode otherwise falls back to the user's Claude instructions.
    if client == "--opencode"
        && !remove
        && original.is_none()
        && let Some(home) = env::var_os("HOME")
        && PathBuf::from(home).join(".claude/CLAUDE.md").try_exists()?
    {
        return Err("creating AGENTS.md would hide ~/.claude/CLAUDE.md in OpenCode. Merge 'rba instructions' into your existing rules instead".into());
    }
    let markdown = matches!(client, "--copilot" | "--opencode");
    let updated = if markdown {
        instructions(
            std::str::from_utf8(original.as_deref().unwrap_or_default())?,
            remove,
        )?
    } else {
        let old: Value =
            serde_json::from_slice(original.as_deref().unwrap_or(b"{}")).map_err(|e| {
                format!(
                    "expected strict JSON, leaving settings unchanged ({e}). Try 'rba instructions'"
                )
            })?;
        let mut config = old.clone();
        settings(&mut config, client, remove)?;
        if config == old {
            println!("No changes to {}", target.display());
            return Ok(());
        }
        format!("{}\n", serde_json::to_string_pretty(&config)?)
    };
    if updated.as_bytes() == original.as_deref().unwrap_or_default() {
        println!("No changes to {}", target.display());
    } else if dry {
        let action = if remove { "remove" } else { "install" };
        let what = match client {
            "--codex" => "PreToolUse (Bash, chain standard RTK if present) and SessionStart",
            "--claude" => "PreToolUse (Bash) and SessionStart",
            "--gemini" => "BeforeTool and AfterTool (run_shell_command), SessionStart",
            _ => INSTRUCTIONS,
        };
        println!("Would {action} RBA in {}\n{what}", target.display());
    } else {
        save(&target, original, &updated)?;
        println!("Updated {}.", target.display());
        if !remove && !markdown {
            println!("Review and trust the RBA hooks in your client, then start a new session.");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn upgrades_only_an_intact_portable_guide() {
        let original = "My preferences\n";
        let current = instructions(original, false).unwrap();
        assert!(current.contains("rba observe --events-file"));
        assert_eq!(instructions(&current, true).unwrap(), original);
        for guide in [PREVIOUS_INSTRUCTIONS, GUARD_INSTRUCTIONS, APPS_INSTRUCTIONS] {
            let previous = format!("{original}\n\n<!-- rba:begin -->\n{guide}\n<!-- rba:end -->\n");
            assert_eq!(instructions(&previous, false).unwrap(), current);
            assert_eq!(instructions(&previous, true).unwrap(), original);
            let customized = previous.replace("Rust", "custom");
            assert!(instructions(&customized, false).is_err());
            assert!(instructions(&customized, true).is_err());
        }
    }
}
