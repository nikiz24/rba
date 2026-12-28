use super::*;

fn peak_mib(s: &Sandbox) -> u64 {
    // Each guard can fit comfortably by itself, but two cannot start even
    // before the first writes anything. No actual pressure on the test host.
    let free = fs2::statvfs(&s.0).unwrap().available_space() >> 20;
    free * 3 / 4
}

fn guard(s: &Sandbox) -> Command {
    guard_with_peak(s, peak_mib(s))
}

fn guard_with_peak(s: &Sandbox, peak_mib: u64) -> Command {
    let peak = peak_mib.to_string();
    let mut cmd = s.rba(&["guard", "--peak-mib", &peak, "--json"]);
    cmd.env("TMPDIR", &s.0);
    cmd
}

fn ready(s: &Sandbox) {
    for _ in 0..300 {
        if s.0.join("ready").is_file() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("guard did not start child");
}

#[test]
fn monitor_preserves_non_utf8_args_exit_stdout_stderr_and_coalesces_devices() {
    use std::os::unix::ffi::OsStrExt;
    let s = Sandbox::new();
    let out = s
        .rba(&[
            "observe",
            "--json",
            "--path",
            ".",
            "--interval-ms",
            "100",
            "--",
            "sh",
            "-c",
            "printf '%s' \"$1\"; echo child >&2; sleep 0.3; exit 17",
            "secret-marker",
        ])
        .env("TMPDIR", &s.0)
        .arg(std::ffi::OsStr::from_bytes(b"plain \xff"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(17));
    assert_eq!(out.stdout, b"plain \xff");
    let log = text(&out.stderr);
    assert!(log.contains("child") && !log.contains("secret-marker"));
    let summary: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    assert_eq!(summary["event"], "rba.disk_summary");
    assert_eq!(summary["volumes"].as_array().unwrap().len(), 1);
    assert!(summary["volumes"][0]["samples"].as_u64().unwrap() >= 3);
    assert!(!s.0.join("cache").exists());
}

#[test]
fn guard_rejects_overlap_then_waits_and_reuses_nested_budget() {
    let s = Sandbox::new();
    let mut first = guard(&s)
        .args(["--", "sh", "-c", "touch ready; read line || :"])
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    ready(&s);
    let refused = guard(&s).args(["--", "touch", "blocked"]).output().unwrap();
    assert_eq!(refused.status.code(), Some(2));
    let event: Value = serde_json::from_slice(&refused.stderr).unwrap();
    assert_eq!(event["event"], "rba.guard_refused");
    assert_eq!(event["started"], false);
    assert!(text(&refused.stderr).contains("insufficient space"));
    assert!(!s.0.join("blocked").exists());
    let mut queued = guard(&s)
        .args(["--wait-secs", "5", "--", "touch", "admitted"])
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(queued.try_wait().unwrap().is_none());
    drop(first.stdin.take());
    assert!(first.wait().unwrap().success());
    assert!(queued.wait().unwrap().success());
    assert!(s.0.join("admitted").exists());
    let inner = guard(&s);
    ok(guard(&s)
        .args(["--", RBA])
        .args(inner.get_args())
        .args(["--", "true"]));
}

#[test]
fn killed_wrapper_keeps_live_child_covered_then_recovers() {
    let s = Sandbox::new();
    let mut first = guard(&s)
        .args(["--", "sh", "-c", "touch ready; read line || :"])
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    ready(&s);
    let input = first.stdin.take();
    first.kill().unwrap();
    first.wait().unwrap();
    assert_eq!(
        guard(&s)
            .args(["--", "true"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(2)
    );
    drop(input);
    ok(guard(&s).args(["--wait-secs", "5", "--", "true"]));
}

#[test]
fn term_to_wrapper_reaches_child_and_releases_space() {
    let s = Sandbox::new();
    let mut first = guard(&s)
        .args(["--", "sh", "-c", "touch ready; exec sleep 4"])
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    ready(&s);
    ok(s.cmd("kill").args(["-TERM", &first.id().to_string()]));
    assert_eq!(first.wait().unwrap().code(), Some(143));
    ok(guard(&s).args(["--", "true"]));
}

#[test]
fn guard_fails_closed_on_unreadable_or_invalid_input() {
    let s = Sandbox::new();
    fs::write(s.0.join("file"), "x").unwrap();
    for args in [
        &["guard", "--peak-mib", "1", "--path", "file/child"][..],
        &["guard", "--peak-mib", "0"],
        &["guard", "--peak-mib", "18446744073709551615"],
        &["guard", "--peak-mib", "2", "--min-free-mib", "999999999"],
        &["observe", "--interval-ms", "1"],
        &["observe", "--peak-mib", "1"],
    ] {
        let out = s
            .rba(args)
            .args(["--", "touch", "started"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?} {out:?}");
    }
    assert!(!s.0.join("started").exists());
    let out = ok(&mut s.rba(&["observe", "--json", "--path", "file/child", "--", "true"]));
    let summary: Value = serde_json::from_str(text(&out.stderr).lines().last().unwrap()).unwrap();
    assert_eq!(summary["complete"], false);
}

#[test]
fn simultaneous_small_guards_share_the_filesystem_when_space_allows() {
    let s = Sandbox::new();
    let tasks: Vec<_> = (0..8)
        .map(|_| {
            s.rba(&["guard", "--peak-mib", "1", "--json", "--", "sleep", "0.05"])
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for child in tasks {
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{}", text(&out.stderr));
    }
}

#[test]
fn wrapped_cargo_keeps_its_private_route_and_json_stream() {
    let s = Sandbox::new();
    let root = s.workspace("core");
    let mut cmd = s.rba(&[
        "guard",
        "--json",
        "--peak-mib",
        "1",
        "--",
        RBA,
        "cargo",
        "check",
        "--workspace",
        "--message-format=json",
    ]);
    cmd.current_dir(&root);
    for attempt in 0..2 {
        let out = ok(&mut cmd);
        let messages = text(&out.stdout)
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(messages.last().unwrap()["reason"], "build-finished");
        assert!(
            messages
                .iter()
                .filter(|m| m["reason"] == "compiler-artifact")
                .all(|m| m["fresh"] == (attempt == 1))
        );
        let summary: Value =
            serde_json::from_str(text(&out.stderr).lines().last().unwrap()).unwrap();
        assert_eq!(summary["event"], "rba.disk_summary");
    }
    assert!(s.slot(&root).join("build").is_dir());
    assert!(!root.join("target/debug/deps").exists());
}

#[test]
fn guard_preview_is_read_only_and_never_executes_the_payload() {
    let s = Sandbox::new();
    let mut cmd = s.rba(&[
        "guard",
        "--dry-run",
        "--json",
        "--peak-mib",
        "3",
        "--temp-peak-mib",
        "1",
        "--",
        "touch",
        "started",
    ]);
    let output = ok(cmd.env("TMPDIR", &s.0));
    assert!(output.stderr.is_empty());
    let forecast: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(forecast["can_start"], true);
    assert_eq!(forecast["volumes"].as_array().unwrap().len(), 1);
    assert_eq!(forecast["volumes"][0]["required_bytes"], 3 * 1024 * 1024);
    assert!(!s.0.join("cache").exists());
    assert!(!s.0.join("started").exists());
    let no = ok(&mut s.rba(&["guard", "--json", "--dry-run", "--peak-mib", "999999999"]));
    let detail: Value = serde_json::from_slice(&no.stdout).unwrap();
    assert_eq!(detail["can_start"], false);
    assert!(detail["volumes"][0]["shortfall_bytes"].as_u64().unwrap() > 0);
    fs::write(s.0.join("file"), "x").unwrap();
    let invalid = s
        .rba(&[
            "guard",
            "--dry-run",
            "--json",
            "--peak-mib",
            "1",
            "--path",
            "file/child",
        ])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    let view: Value = serde_json::from_slice(&invalid.stdout).unwrap();
    assert!(view["can_start"].is_null());
    assert_eq!(view["complete"], false);
    assert!(!s.0.join("cache").exists());
}

#[test]
fn preview_accounts_for_live_guards_and_leaves_stale_records_alone() {
    let s = Sandbox::new();
    // Concurrent builds can change free space between the reservation and preview.
    // Both commands must request the exact same peak for the comparison below.
    let peak = peak_mib(&s);
    let request = || guard_with_peak(&s, peak);
    let mut child = request()
        .args(["--", "sh", "-c", "touch ready; read line || :"])
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    ready(&s);
    let stale =
        s.0.join("cache/v1/reservations/00000000000000000000000000000000");
    fs::write(&stale, "stale").unwrap();
    let check =
        || -> Value { serde_json::from_slice(&ok(request().arg("--dry-run")).stdout).unwrap() };
    let during = check();
    assert_eq!(during["can_start"], false);
    let v = &during["volumes"][0];
    assert_eq!(v["active_reservations"], 1);
    assert_eq!(v["peak_bytes"], peak * 1024 * 1024);
    assert_eq!(v["active_peak_bytes"], v["peak_bytes"]);
    assert!(v["shortfall_bytes"].as_u64().unwrap() > 0);
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    assert_eq!(check()["can_start"], true);
    assert_eq!(fs::read_to_string(stale).unwrap(), "stale");
}

#[test]
fn temp_override_applies_to_a_separate_device_only() {
    use std::os::unix::fs::MetadataExt;
    let s = Sandbox::new();
    let root = s.0.metadata().unwrap().dev();
    let Some(temp) = ["/dev/shm", "/tmp", "/"]
        .into_iter()
        .find(|p| Path::new(p).metadata().is_ok_and(|m| m.dev() != root))
    else {
        return;
    };
    let preview = ok(s
        .rba(&[
            "guard",
            "--dry-run",
            "--peak-mib",
            "7",
            "--temp-peak-mib",
            "2",
            "--json",
        ])
        .env("TMPDIR", temp));
    let out: Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(out["volumes"].as_array().unwrap().len(), 2);
    assert_eq!(out["volumes"][0]["peak_bytes"], 7 * 1024 * 1024);
    assert_eq!(out["volumes"][1]["peak_bytes"], 2 * 1024 * 1024);
    let result = ok(s
        .rba(&[
            "guard",
            "--peak-mib",
            "7",
            "--temp-peak-mib",
            "2",
            "--json",
            "--",
            "true",
        ])
        .env("TMPDIR", temp));
    let summary: Value =
        serde_json::from_str(text(&result.stderr).lines().last().unwrap()).unwrap();
    assert_eq!(
        summary["volumes"][1]["peak_bytes"],
        out["volumes"][1]["peak_bytes"]
    );
}

fn events(path: &Path) -> Vec<Value> {
    let data = fs::read_to_string(path).unwrap();
    assert!(data.ends_with('\n'));
    data.lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn dedicated_events_keep_child_bytes_separate_even_with_identical_event_names() {
    use std::os::unix::fs::PermissionsExt;
    let s = Sandbox::new();
    for (index, flags) in [&["observe"][..], &["guard", "--json", "--peak-mib", "1"]]
        .iter()
        .enumerate()
    {
        let path = s.0.join(format!("output {index}.jsonl"));
        let script =
            r#"printf 'out\377'; printf '{"event":"rba.disk_summary"}\nprogress\376' >&2; exit 17"#;
        let out = s
            .rba(flags)
            .arg("--events-file")
            .arg(&path)
            .args(["--", "sh", "-c", script, "private-argument"])
            .env("UNRELATED", "private-environment")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(17));
        assert_eq!(out.stdout, b"out\xff");
        assert_eq!(
            out.stderr,
            b"{\"event\":\"rba.disk_summary\"}\nprogress\xfe"
        );
        let data = events(&path);
        assert_eq!(
            data.iter()
                .filter(|e| e["event"] == "rba.disk_summary")
                .count(),
            1
        );
        assert_eq!(data.last().unwrap()["exit_code"], 17);
        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("private-argument") && !raw.contains("private-environment"));
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
    }
}

#[test]
fn refused_guard_and_pressure_are_recorded_only_in_the_event_file() {
    let s = Sandbox::new();
    let out = s
        .rba(&[
            "guard",
            "--peak-mib",
            "999999999",
            "--events-file",
            "refused",
            "--",
            "touch",
            "started",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stderr.is_empty() && out.stdout.is_empty() && !s.0.join("started").exists());
    let records = events(&s.0.join("refused"));
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["event"], "rba.guard_refused");
    let out = ok(s
        .rba(&[
            "observe",
            "--events-file",
            "warnings",
            "--min-free-mib",
            "999999999",
            "--",
            "true",
        ])
        .env("TMPDIR", &s.0));
    assert!(out.stderr.is_empty() && out.stdout.is_empty());
    let records = events(&s.0.join("warnings"));
    assert_eq!(records.len(), 2);
    assert_eq!(records[0]["event"], "rba.disk_pressure");
    assert_eq!(records[1]["event"], "rba.disk_summary");
}

#[test]
fn nested_guards_only_receive_their_own_events() {
    let s = Sandbox::new();
    let out = s
        .rba(&[
            "guard",
            "--peak-mib",
            "5",
            "--events-file",
            "outer",
            "--",
            RBA,
            "guard",
            "--peak-mib",
            "1",
            "--events-file",
            "inner",
            "--",
            "sh",
            "-c",
            "printf progress >&2; exit 13",
        ])
        .output()
        .unwrap();
    assert_eq!(out.stderr, b"progress");
    assert_eq!(out.status.code(), Some(13));
    for (name, peak) in [("inner", 1), ("outer", 5)] {
        let records = events(&s.0.join(name));
        let summaries: Vec<_> = records
            .iter()
            .filter(|e| e["event"] == "rba.disk_summary")
            .collect();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0]["peak_bytes"], peak * 1024 * 1024);
        assert_eq!(summaries[0]["exit_code"], 13);
    }
}

#[test]
fn unusable_event_channels_never_start_a_child_or_truncate_another_run() {
    let s = Sandbox::new();
    fs::write(s.0.join("occupied"), "keep").unwrap();
    std::os::unix::fs::symlink("missing", s.0.join("link")).unwrap();
    for name in [".", "missing/subdir", "occupied", "link"] {
        let result = s
            .rba(&[
                "guard",
                "--peak-mib",
                "1",
                "--events-file",
                name,
                "--",
                "touch",
                "started",
            ])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2));
        assert!(text(&result.stderr).contains("cannot create events file"));
    }
    for opts in [
        &["observe", "--events-file", "new", "--events-file", "second"][..],
        &[
            "guard",
            "--peak-mib",
            "1",
            "--dry-run",
            "--events-file",
            "new",
        ],
    ] {
        let out = s
            .rba(opts)
            .args(["--", "touch", "started"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
    }
    assert_eq!(fs::read(s.0.join("occupied")).unwrap(), b"keep");
    for name in ["new", "second", "missing", "cache", "started"] {
        assert!(!s.0.join(name).exists());
    }
}

fn file_size_limit(cmd: &mut Command, bytes: u64) {
    use std::os::unix::process::CommandExt;
    // SAFETY: only set the child's resource limit before exec. The
    // test runner and the host filesystem are unaffected.
    unsafe {
        cmd.pre_exec(move || {
            let limit = libc::rlimit {
                rlim_cur: bytes as _,
                rlim_max: bytes as _,
            };
            if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[test]
fn event_file_must_accept_a_summary_before_starting_the_child() {
    let s = Sandbox::new();
    for flags in [&["observe"][..], &["guard", "--peak-mib", "1"]] {
        for bytes in [0, 80] {
            let name = format!("{}-{bytes}.jsonl", flags[0]);
            let mut cmd = s.rba(flags);
            cmd.args([
                "--events-file",
                &name,
                "--",
                "sh",
                "-c",
                "printf started; exit 17",
            ]);
            file_size_limit(&mut cmd, bytes);
            let output = cmd.output().unwrap();
            assert!(
                output.stdout.is_empty(),
                "{flags:?} {bytes} bytes: {output:?}"
            );
            assert_eq!(output.status.code(), Some(2));
            assert!(text(&output.stderr).contains("events file"));
            assert!(!s.0.join(name).exists());
        }
    }
    assert!(!s.0.join("cache").exists());
}

#[test]
fn event_limit_reached_during_build_preserves_complete_lines_and_child_status() {
    let s = Sandbox::new();
    // The extra path becomes readable during the second run, so there
    // will be one additional pressure event before the final summary.
    fs::write(s.0.join("blocker"), "").unwrap();
    let observe = |file: &str, script: &str| {
        let mut cmd = s.rba(&[
            "observe",
            "--events-file",
            file,
            "--min-free-mib",
            "999999999",
            "--path",
            "blocker/out",
            "--",
            "sh",
            "-c",
            script,
        ]);
        cmd.env("TMPDIR", &s.0);
        cmd
    };
    ok(&mut observe("baseline", "true"));
    let baseline = fs::read_to_string(s.0.join("baseline")).unwrap();
    // Allow room for differences in the number of digits in disk readings,
    // but not enough for an additional event.
    let summary_bytes = baseline.lines().last().unwrap().len() as u64 + 64;
    let mut early = observe("early", "printf started");
    file_size_limit(&mut early, summary_bytes);
    let output = early.output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(text(&output.stderr).contains("after initial sampling"));
    let records = events(&s.0.join("early"));
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["event"], "rba.disk_pressure");

    let mut limited = observe("limited", "mv blocker moved; printf done; exit 17");
    file_size_limit(&mut limited, baseline.len() as u64 + 64);
    let output = limited.output().unwrap();
    assert_eq!(output.status.code(), Some(17));
    assert_eq!(output.stdout, b"done");
    assert_eq!(
        text(&output.stderr)
            .matches("event output incomplete")
            .count(),
        1
    );
    let records = events(&s.0.join("limited"));
    assert_eq!(records.len(), 2);
    assert!(records.iter().all(|r| r["event"] == "rba.disk_pressure"));
}

#[test]
fn lifecycle_limit_counts_every_remaining_json_line() {
    let s = Sandbox::new();
    let observe = |file: &str, child: &str| {
        s.rba(&[
            "observe",
            "--events-file",
            file,
            "--lifecycle",
            "--",
            "sh",
            "-c",
            child,
        ])
    };
    ok(&mut observe("baseline", "true"));
    let mut limited = observe("limited", "touch started");
    file_size_limit(
        &mut limited,
        fs::metadata(s.0.join("baseline")).unwrap().len() - 10,
    );
    let out = limited.output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out.stderr).contains("after initial sampling"));
    assert!(!s.0.join("started").exists());
}
