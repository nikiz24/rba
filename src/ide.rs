//! rust-analyzer override commands are argv arrays, never shell strings.
//! Print only the requested settings. Never inspect or edit an IDE config.
use crate::Result;
use serde_json::json;

pub fn print(args: &[&str]) -> Result<()> {
    let check = [
        "rba",
        "cargo",
        "check",
        "--workspace",
        "--all-targets",
        "--message-format=json",
    ];
    let mut scripts = check.to_vec();
    scripts.push("--keep-going");
    let settings = match args {
        [] | ["--vscode"] => json!({
            "rust-analyzer.cargo.buildScripts.overrideCommand": scripts,
            "rust-analyzer.check.overrideCommand": check,
        }),
        ["--lsp"] => json!({
            "cargo": {"buildScripts": {"overrideCommand": scripts}},
            "check": {"overrideCommand": check},
        }),
        _ => return Err("usage: rba ide [--vscode | --lsp]".into()),
    };
    println!("{}", serde_json::to_string_pretty(&settings)?);
    Ok(())
}
