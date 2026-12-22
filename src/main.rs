mod agents;
mod apps;
mod cache;
mod hooks;
mod ide;
mod layout;
mod metadata;
mod plan;
mod reuse;
mod share;
mod ui;

use serde_json::Value;
use std::collections::BTreeSet;
use std::env;
use std::ffi::OsStr;
use std::io::{self, BufRead, Write};
use std::process::{Command, ExitStatus, Stdio};
use std::time::Instant;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const HELP: &str = "Rust Build Assistant — Cargo proxy for coding agents

  rba init -g <--codex|--claude|--gemini|--copilot|--opencode> [--dry-run] [--uninstall]
  rba instructions                    print portable instructions for coding agents
  rba cargo <command> [args...]       preserve Cargo's target and test selection
  rba plan [--base REV | --changes-json FILE] [--json]  preview affected packages
  rba plan --apps [--json]            prioritize Rust, Apple, Android and web checks
  rba test --affected [--base REV]    run selected packages and report build reuse
  rba ide [--vscode | --lsp]          print rust-analyzer settings without editing files
  rba ui [--no-open | --export FILE]  launch local dashboard or save offline snapshot
  rba doctor [--json] [-- cargo ...]  predict a build route without running it
  rba observe [options] -- CMD ...   sample disk space while running any build
  rba observe --events-file FILE -- CMD ...  isolate JSON events from child logs
  rba guard --peak-mib N [options] -- CMD ...  reserve space with other guards
  rba guard --peak-mib N --dry-run --json  check free space and active reservations
  rba status [--json [--apps] [--path DIR]...]  report usage, optional read-only directories
  rba storage [--json]                show policy and a quick disk snapshot with --json
  rba storage --alerts auto|always|off  control disk notices in hooks independently of GC
  rba storage --strict --max-mib N [--min-free-mib N]
                                      enforce after builds, including recent caches
  rba storage --reset                 reset storage limits, keep alerts and caches
  rba limits [--jobs N] [--memory-mib N] | --reset  set guard budgets (Unix)
  rba pool trust DIR ... | check --manifest-path FILE [--diagnose]  trusted offline checks (Unix)
  rba share [--root DIR | --off]      choose one trusted parent for new shared builds
  rba reuse [DIR ...] [--observed] [--nested] [--find NAME] [--json]  review reuse candidates
  rba consumers [DIR] [--json]        list known projects using a local library
  rba gc [--strict] [--apply] [--json] preview or collect managed caches
  rba gc --aggressive [--min-free-mib N] [--apply] [--json]
                                      recover free space from idle managed caches
  rba bypass cargo <command> [...]    run native Cargo without RBA

Defaults: up to 2 jobs, working tree vs HEAD, 20 GiB budget, 14 days idle.
Environment: RBA_HOME, RBA_MAX_GIB (or RBA_MAX_MIB), RBA_MAX_AGE_DAYS, RBA_AUTO_GC=0,
             RBA_STRICT=1, RBA_MIN_FREE_MIB, RBA_DISK_ALERTS, RBA_JOBS=0 for native parallelism,
             RBA_MANIFEST_PRIVATE=1 for verified explicit manifests, RBA_TRACE=1 for diagnostics.";

fn trace(message: std::fmt::Arguments<'_>) {
    if env::var("RBA_TRACE").as_deref() == Ok("1") {
        eprintln!("rba: {message}");
    }
}

fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            eprintln!("rba: {err}");
            std::process::exit(2);
        }
    }
}

fn run() -> Result<i32> {
    // Cargo can pass non-UTF-8 filenames to a binary. Parse only RBA's
    // own options as text. The subprocess always receives the original argv.
    let raw: Vec<_> = env::args_os().skip(1).collect();
    match raw.as_slice() {
        [mode, args @ ..] if mode == "observe" || mode == "guard" => {
            return cache::observe::run(mode == "guard", args);
        }
        [cargo, args @ ..] if cargo == "cargo" => return proxy(args, false, false, None),
        [prefix, cargo, args @ ..] if prefix == "rtk" && cargo == "cargo" => {
            return proxy(args, true, false, None);
        }
        [prefix, cargo, args @ ..] if prefix == "bypass" && cargo == "cargo" => {
            return Ok(exit_code(Command::new("cargo").args(args).status()?));
        }
        _ => (),
    }
    let args = raw
        .iter()
        .map(|a| a.to_str())
        .collect::<Option<Vec<_>>>()
        .ok_or("expected UTF-8 RBA options")?;
    match args.as_slice() {
        [] | ["help" | "-h" | "--help"] => println!("{HELP}"),
        ["-V" | "--version"] => println!("rba {}", env!("CARGO_PKG_VERSION")),
        ["init", flags @ ..] => agents::init(flags)?,
        ["instructions"] => println!("{}", agents::INSTRUCTIONS),
        ["hook", "session"] => hooks::session()?,
        ["hook", client @ ("codex" | "claude")] => hooks::bash(client)?,
        ["hook", "gemini"] => hooks::gemini()?,
        ["hook", "codex", "--rtk"] => return hooks::rtk(),
        ["ide", args @ ..] => ide::print(args)?,
        ["ui" | "gui", args @ ..] => ui::run(args)?,
        ["doctor", args @ ..] => cache::doctor(args)?,
        ["status", args @ ..] => cache::report(false, args)?,
        ["storage", args @ ..] => cache::configure(&cache::root()?, args)?,
        #[cfg(unix)]
        ["limits", rest @ ..] => cache::reservation::configure(rest)?,
        #[cfg(unix)]
        ["pool", rest @ ..] => return cache::pool::run(rest),
        ["share", rest @ ..] => share::configure(&cache::root()?, rest)?,
        ["reuse", rest @ ..] => reuse::run(rest)?,
        ["consumers", rest @ ..] => share::consumers(&cache::root()?, rest)?,
        ["gc", "--auto"] => cache::automatic()?,
        ["gc", args @ ..] => cache::report(true, args)?,
        ["plan", options @ ..] => plan::preview(options)?,
        ["test", "--affected", options @ ..] => {
            let plan = plan::for_test(options)?;
            plan.print();
            let mut args = plan.args.iter().map(String::as_str).collect::<Vec<_>>();
            args.push("--message-format=json-render-diagnostics");
            return proxy(&args, false, true, plan.layout);
        }
        _ => return Err(format!("unrecognized arguments\n{HELP}").into()),
    }
    Ok(0)
}

fn exit_code(status: ExitStatus) -> i32 {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return 128 + signal;
    }
    status.code().unwrap_or(1)
}

fn manageable(args: &[&str]) -> bool {
    matches!(
        args.first(),
        Some(&("check" | "test" | "build" | "clippy" | "run"))
    ) && !args.iter().take_while(|&&a| a != "--").any(|a| {
        matches!(*a, "-h" | "--help" | "-V" | "--version")
            || ["--manifest-path", "--target-dir", "--config", "-m", "-Z"]
                .iter()
                .any(|prefix| a.starts_with(prefix))
    })
}

// A requested output format is part of the command's contract. In
// particular RTK summaries can consume Cargo JSON and libtest's --list.
fn raw_output(args: &[&str]) -> bool {
    let mut sections = args.splitn(2, |a| *a == "--");
    let cargo = sections.next().unwrap_or_default();
    cargo.first() == Some(&"run")
        || cargo.iter().any(|arg| {
            matches!(
                arg.split('=').next().unwrap(),
                "--message-format"
                    | "--verbose"
                    | "--quiet"
                    | "--no-run"
                    | "--color"
                    | "--help"
                    | "--version"
                    | "-h"
                    | "-V"
            ) || arg.strip_prefix('-').is_some_and(|flags| {
                !flags.is_empty() && flags.bytes().all(|b| matches!(b, b'v' | b'q'))
            })
        })
        || cargo.first() == Some(&"test")
            && sections.next().is_some_and(|harness| {
                harness.iter().any(|arg| {
                    matches!(
                        arg.split('=').next().unwrap(),
                        "--list"
                            | "--nocapture"
                            | "--no-capture"
                            | "--show-output"
                            | "--format"
                            | "--report-time"
                            | "--help"
                            | "-h"
                            | "--quiet"
                            | "-q"
                    )
                })
            })
}

fn proxy(
    args: &[impl AsRef<OsStr>],
    rtk: bool,
    count: bool,
    layout: Option<layout::Layout>,
) -> Result<i32> {
    let parsed = args
        .iter()
        .map_while(|arg| arg.as_ref().to_str())
        .collect::<Vec<_>>();
    let mut cmd = if rtk && parsed.len() == args.len() && !raw_output(&parsed) {
        let mut c = Command::new("rtk");
        c.arg("cargo");
        c
    } else {
        Command::new("cargo")
    };
    // Keep the subcommand first for RTK and RBA flags before the separator.
    let (head, rest) = args.split_at(args.len().min(1));
    cmd.args(head);
    // An opaque Cargo-side argument may specify its own directory. Only
    // interpret a complete Cargo command or a prefix ending at its separator.
    let lease = if parsed.len() == args.len() || parsed.contains(&"--") {
        cache::prepare(&mut cmd, &parsed, layout)?
    } else {
        None
    };
    cmd.args(rest);
    let code = if count {
        run_tests(cmd)?
    } else {
        exit_code(cmd.status()?)
    };
    if let Some(lease) = lease {
        lease.finish();
    }
    Ok(code)
}

fn run_tests(mut cmd: Command) -> Result<i32> {
    // Only our explicit test runner requests Cargo JSON. libtest and user output
    // after build-finished must pass through even when it looks like JSON.
    let start = Instant::now();
    let mut child = cmd.stdout(Stdio::piped()).spawn()?;
    let mut reader = io::BufReader::new(child.stdout.take().unwrap());
    let (mut fresh, mut rebuilt) = (0, 0);
    let (mut reused, mut built) = (BTreeSet::new(), BTreeSet::new());
    let mut line = Vec::new();
    let mut out = io::stdout().lock();
    while reader.read_until(b'\n', &mut line)? != 0 {
        if let Ok(msg) = serde_json::from_slice::<Value>(&line) {
            match msg["reason"].as_str() {
                Some("build-finished") => break,
                Some("compiler-artifact") => {
                    let name = msg["target"]["name"].as_str().unwrap_or("?").to_owned();
                    if msg["fresh"] == true {
                        fresh += 1;
                        reused.insert(name);
                    } else {
                        rebuilt += 1;
                        built.insert(name);
                    }
                }
                Some("build-script-executed") => (),
                _ => out.write_all(&line)?,
            }
        } else {
            out.write_all(&line)?;
        }
        line.clear();
    }
    io::copy(&mut reader, &mut out)?;
    let code = exit_code(child.wait()?);
    for (label, names) in [("fresh", reused), ("rebuilt", built)] {
        if names.is_empty() {
            continue;
        }
        let more = names.len().saturating_sub(8);
        let mut list = names.into_iter().take(8).collect::<Vec<_>>().join(", ");
        if more > 0 {
            list.push_str(&format!(" (+{more})"));
        }
        eprintln!("rba: {label} targets: {list}");
    }
    eprintln!(
        "rba: {fresh} fresh, {rebuilt} rebuilt, {:.2}s, exit {code}",
        start.elapsed().as_secs_f64()
    );
    Ok(code)
}
