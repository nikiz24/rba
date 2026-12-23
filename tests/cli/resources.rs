use super::*;
use std::process::Child;

fn guard(s: &Sandbox, args: &[&str]) -> Command {
    let mut cmd = s.rba(&["guard", "--peak-mib", "2"]);
    cmd.env("TMPDIR", &s.0).args(args);
    cmd
}

fn preview(mut c: Command) -> Value {
    serde_json::from_slice(&ok(c.args(["--dry-run", "--json"])).stdout).unwrap()
}

fn wait_until(mut test: impl FnMut() -> bool) {
    for _ in 0..500 {
        if test() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("guard failed to reach expected state");
}

fn hold(s: &Sandbox, args: &[&str]) -> Child {
    let mut child = guard(s, args)
        .args(["--", "sh", "-c", "touch ready; read line || :"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_until(|| s.0.join("ready").exists());
    assert!(child.try_wait().unwrap().is_none());
    child
}

fn queued(s: &Sandbox) {
    wait_until(|| {
        fs::read_dir(s.0.join("cache/v1/reservations"))
            .unwrap()
            .any(|e| {
                e.unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("queue-")
            })
    });
}

#[test]
fn limits_are_atomic_preview_is_read_only_and_queue_is_fair() {
    let s = Sandbox::new();
    assert_eq!(preview(guard(&s, &["--jobs", "2"]))["can_start"], true);
    assert!(!s.0.join("cache").exists());
    ok(&mut s.rba(&["limits", "--jobs", "4", "--memory-mib", "80"]));
    let mut live = hold(&s, &["--jobs", "2", "--memory-mib", "30"]);
    assert!(
        !s.rba(&["limits", "--reset"])
            .output()
            .unwrap()
            .status
            .success()
    );
    for (jobs, mem, why) in [
        ("3", "5", "jobs"),
        ("2", "51", "memory"),
        ("5", "1", "over_limit"),
    ] {
        let row = preview(guard(&s, &["--jobs", jobs, "--memory-mib", mem]));
        assert_eq!(row["resources"]["available_jobs"], 2);
        assert_eq!(row["resources"]["available_memory_mib"], 50);
        assert_eq!(row["resources"]["blocked_by"], why);
    }
    let pending = guard(
        &s,
        &[
            "--jobs",
            "4",
            "--memory-mib",
            "70",
            "--wait-secs",
            "8",
            "--json",
            "--",
            "true",
        ],
    )
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    queued(&s);
    for _ in 0..4 {
        let small = preview(guard(&s, &["--jobs", "1", "--memory-mib", "1"]));
        assert_eq!(small["resources"]["blocked_by"], "queue");
    }
    assert!(live.wait().unwrap().success());
    let result = pending.wait_with_output().unwrap();
    assert!(result.status.success());
    assert!(text(&result.stderr).contains("\"waited_for\":\"jobs\""));
    ok(&mut s.rba(&["limits", "--reset"]));
}

#[test]
fn blocked_writer_neither_spends_jobs_nor_blocks_independent_work() {
    let s = Sandbox::new();
    ok(&mut s.rba(&["limits", "--jobs", "4"]));
    let mut live = hold(&s, &["--jobs", "2", "--exclusive", "a"]);
    let mut pending = guard(
        &s,
        &[
            "--jobs",
            "2",
            "--exclusive",
            "a",
            "--wait-secs",
            "8",
            "--",
            "touch",
            "blocked",
        ],
    )
    .stderr(Stdio::null())
    .spawn()
    .unwrap();
    queued(&s);
    ok(&mut guard(
        &s,
        &["--jobs", "2", "--exclusive", "b", "--", "true"],
    ));
    assert!(!s.0.join("blocked").exists());
    pending.kill().unwrap();
    pending.wait().unwrap();
    assert!(live.wait().unwrap().success());
    ok(&mut guard(
        &s,
        &["--jobs", "4", "--exclusive", "a", "--", "true"],
    ));
}

#[test]
fn siblings_share_parent_disk_and_job_allowances() {
    let s = Sandbox::new();
    let mut parent = hold(&s, &["--jobs", "4", "--memory-mib", "20"]);
    // Read the test guard's token here so each invocation is a direct child.
    let token = fs::read_dir(s.0.join("cache/v1/reservations"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .find(|s| s.len() == 32)
        .unwrap();
    let nested = |peak: &str, jobs: &str| {
        let mut c = s.rba(&[
            "guard",
            "--peak-mib",
            peak,
            "--jobs",
            jobs,
            "--memory-mib",
            "10",
        ]);
        c.env("RBA_GUARD_TOKEN", &token).env("TMPDIR", &s.0);
        c
    };
    assert_eq!(
        preview(nested("1", "5"))["resources"]["blocked_by"],
        "nested_budget"
    );
    let mut sibling = nested("1", "2")
        .args(["--", "sh", "-c", "touch nested; read x || :"])
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until(|| s.0.join("nested").exists());
    assert_eq!(preview(nested("1", "3"))["resources"]["blocked_by"], "jobs");
    let denied = preview(nested("2", "2"));
    assert_eq!(denied["resources"]["blocked_by"], "disk");
    assert_eq!(denied["volumes"][0]["can_start"], false);
    assert_eq!(preview(nested("1", "2"))["can_start"], true);
    assert!(sibling.wait().unwrap().success());
    assert!(parent.wait().unwrap().success());
}

fn task(s: &Sandbox, cold: &str, id: &str) -> Command {
    let mut c = s.rba(&[
        "guard",
        "--peak-mib",
        cold,
        "--task",
        "compile",
        "--fingerprint",
        id,
        "--warm-peak-mib",
        "1",
        "--margin-mib",
        "3",
        "--cache-marker",
        "marker",
    ]);
    c.env("TMPDIR", &s.0);
    c
}

#[test]
fn success_proof_and_history_are_separate_from_hard_floors() {
    let s = Sandbox::new();
    let large = "10000000000";
    let cold = preview(task(&s, large, "a"));
    assert_eq!(cold["can_start"], false);
    assert!(!s.0.join("cache").exists());
    ok(task(&s, "2", "a").args(["--", "touch", "marker"]));
    for _ in 0..2 {
        ok(task(&s, large, "a").args(["--", "true"]));
    }
    let row = preview(task(&s, large, "a"));
    let info = &row["resources"]["cache"];
    assert_eq!(info["tier"], "warm");
    let history = &info["volume_history"][0];
    assert_eq!(history["cold"]["count"], 1);
    assert_eq!(history["warm"]["count"], 2);
    assert!(history["warm"]["suggested_peak_bytes"].as_u64().unwrap() >= 3 << 20);
    assert_eq!(preview(task(&s, large, "b"))["can_start"], false);
    let mut floor = task(&s, large, "a");
    floor.args(["--min-free-mib", large]);
    assert_eq!(preview(floor)["can_start"], false);
    assert!(
        !task(&s, large, "a")
            .args(["--", "false"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(
        preview(task(&s, large, "a"))["resources"]["cache"]["reason"],
        "no_success"
    );
}

#[test]
fn queued_cache_eviction_forces_cold_recheck_and_overlap_excludes_history() {
    let s = Sandbox::new();
    let mut live = hold(&s, &["--exclusive", "writer"]);
    ok(task(&s, "2", "a").args(["--", "touch", "marker"]));
    let row = preview(task(&s, "2", "a"));
    assert_eq!(
        row["resources"]["cache"]["volume_history"][0]["cold"]["count"],
        0
    );
    let mut pending = task(&s, "10000000000", "a")
        .args([
            "--exclusive",
            "writer",
            "--wait-secs",
            "1",
            "--json",
            "--",
            "touch",
            "wrong",
        ])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    queued(&s);
    fs::remove_file(s.0.join("marker")).unwrap();
    assert!(live.wait().unwrap().success());
    wait_until(|| {
        !fs::read_dir(s.0.join("cache/v1/reservations"))
            .unwrap()
            .any(|e| {
                e.unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("queue-")
            })
    });
    assert!(pending.try_wait().unwrap().is_none());
    ok(guard(&s, &["--exclusive", "writer"]).args(["--", "true"]));
    let out = pending.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out.stderr).contains("missing_marker"));
    assert!(!s.0.join("wrong").exists());
}

#[test]
fn lifecycle_is_private_and_never_changes_explicit_parallelism() {
    let s = Sandbox::new();
    let mut c = guard(
        &s,
        &[
            "--jobs",
            "2",
            "--export-jobs",
            "--events-file",
            "events",
            "--lifecycle",
            "--trace-id",
            "tag777",
        ],
    );
    let out = ok(c.env("CARGO_BUILD_JOBS", "7").args([
        "--",
        "sh",
        "-c",
        r#"printf '%s' "$CARGO_BUILD_JOBS"; echo confidential >&2; ! env |grep -q tag777"#,
    ]));
    assert_eq!(out.stdout, b"7");
    assert_eq!(out.stderr, b"confidential\n");
    let log = fs::read_to_string(s.0.join("events")).unwrap();
    assert!(!log.contains("confidential") && !log.contains(s.0.to_str().unwrap()));
    let stages = log
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|v| v["event"] != "rba.disk_pressure")
        .collect::<Vec<_>>();
    for (i, stage) in [
        "received",
        "admitted",
        "child_started",
        "child_exited",
        "disk_summary",
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(stages[i]["event"], format!("rba.{stage}"));
        assert_eq!(stages[i]["trace_id"], "tag777");
        assert_eq!(stages[i]["clock"], "monotonic");
    }
    let summary = stages.last().unwrap();
    let sum: u64 = [
        "preflight_ms",
        "wait_ms",
        "launch_ms",
        "child_ms",
        "teardown_ms",
    ]
    .iter()
    .map(|k| summary[k].as_u64().unwrap())
    .sum();
    assert!(summary["total_ms"].as_u64().unwrap().abs_diff(sum) <= 5);
    let out = ok(&mut guard(
        &s,
        &[
            "--jobs",
            "2",
            "--export-jobs",
            "--",
            "sh",
            "-c",
            "printf %s \"$CARGO_BUILD_JOBS\"",
        ],
    ));
    assert_eq!(out.stdout, b"2");
}

#[test]
fn failed_launch_has_no_child_measurement() {
    let s = Sandbox::new();
    let out = guard(
        &s,
        &[
            "--events-file",
            "fail",
            "--lifecycle",
            "--",
            "./missing-binary",
        ],
    )
    .output()
    .unwrap();
    assert!(!out.status.success());
    let log = fs::read_to_string(s.0.join("fail")).unwrap();
    let last: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    assert_eq!(last["event"], "rba.launch_failed");
    assert!(last["child_ms"].is_null());
}

#[test]
fn replacement_or_symlink_invalidates_a_successful_marker() {
    let s = Sandbox::new();
    ok(task(&s, "2", "key").args(["--", "touch", "marker"]));
    assert_eq!(
        preview(task(&s, "2", "key"))["resources"]["cache"]["tier"],
        "warm"
    );
    let marker = s.0.join("marker");
    fs::rename(&marker, s.0.join("old")).unwrap();
    fs::write(&marker, "").unwrap();
    let row = preview(task(&s, "2", "key"));
    assert_eq!(row["resources"]["cache"]["reason"], "changed_evidence");
    fs::rename(&marker, s.0.join("copy")).unwrap();
    std::os::unix::fs::symlink("old", &marker).unwrap();
    let row = preview(task(&s, "2", "key"));
    assert_eq!(row["resources"]["cache"]["tier"], "cold");
    assert_eq!(row["resources"]["cache"]["reason"], "missing_marker");
}

#[test]
fn jobserver_flags_and_user_arguments_take_precedence() {
    let s = Sandbox::new();
    for name in ["CARGO_MAKEFLAGS", "MAKEFLAGS"] {
        let out = ok(guard(
            &s,
            &[
                "--jobs",
                "3",
                "--export-jobs",
                "--",
                "sh",
                "-c",
                "printf %s \"$CARGO_BUILD_JOBS\"",
            ],
        )
        .env(name, "-j2"));
        assert!(out.stdout.is_empty());
    }
    for arg in ["-j4", "--jobs=4"] {
        let out = ok(&mut guard(
            &s,
            &[
                "--jobs",
                "3",
                "--export-jobs",
                "--",
                "sh",
                "-c",
                "printf %s \"$CARGO_BUILD_JOBS\"",
                "_",
                arg,
            ],
        ));
        assert!(out.stdout.is_empty());
    }
}

fn saved_task(s: &Sandbox) -> PathBuf {
    let mut files = fs::read_dir(s.0.join("cache/v1/reservations/history")).unwrap();
    let path = files.next().unwrap().unwrap().path();
    assert!(files.next().is_none());
    path
}

#[test]
fn malformed_history_is_refused_before_the_child_starts() {
    let s = Sandbox::new();
    ok(task(&s, "2", "a").args(["--", "touch", "marker"]));
    let path = saved_task(&s);
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for samples in [
        serde_json::json!([]),
        serde_json::json!({"warm":"bad"}),
        serde_json::json!({"cold":{"1":[false]}}),
    ] {
        record["samples"] = samples;
        fs::write(&path, record.to_string()).unwrap();
        let out = task(&s, "2", "a")
            .args(["--", "touch", "wrong"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(text(&out.stderr).contains("invalid usage history"));
        assert!(!s.0.join("wrong").exists());
    }
}

#[test]
fn old_task_history_is_read_only_in_preview_and_migrates_when_idle() {
    let s = Sandbox::new();
    ok(task(&s, "2", "a").args(["--", "touch", "marker"]));
    let dir = s.0.join("cache/v1/reservations");
    let current = saved_task(&s);
    let saved = fs::read(&current).unwrap();
    let old = dir.join(current.file_name().unwrap());
    let mut live = hold(&s, &[]);
    fs::rename(&current, &old).unwrap();
    fs::remove_dir(dir.join("history")).unwrap();

    let info = preview(task(&s, "2", "a"));
    assert_eq!(info["resources"]["cache"]["tier"], "warm");
    ok(guard(&s, &["--", "true"]).env("TMPDIR", &s.0));
    assert_eq!(fs::read(&old).unwrap(), saved);
    assert!(!dir.join("history").exists());
    assert!(live.wait().unwrap().success());

    assert_eq!(
        preview(task(&s, "2", "a"))["resources"]["cache"]["tier"],
        "warm"
    );
    assert!(!dir.join("history").exists());
    ok(&mut guard(&s, &["--", "true"]));
    assert!(!old.exists());
    assert_eq!(fs::read(&current).unwrap(), saved);
    ok(task(&s, "2", "a").args(["--", "true"]));
    let info = preview(task(&s, "2", "a"));
    let history = &info["resources"]["cache"]["volume_history"][0];
    assert_eq!(history["cold"]["count"], 1);
    assert_eq!(history["warm"]["count"], 1);
}

#[test]
fn migration_is_bounded_and_skips_unrecognized_files() {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let s = Sandbox::new();
    let dir = s.0.join("cache/v1/reservations");
    fs::create_dir_all(&dir).unwrap();
    let unrelated = dir.join("task-not-a-key.json");
    fs::write(&unrelated, "keep").unwrap();
    for i in 0..70 {
        let name = format!("task-{i}");
        let mut hasher = DefaultHasher::new();
        name.hash(&mut hasher);
        let file = dir.join(format!("task-{:016x}.json", hasher.finish()));
        fs::write(file, json!({"key": name, "samples": {}}).to_string()).unwrap();
    }
    let migrated = || fs::read_dir(dir.join("history")).unwrap().count();
    ok(&mut guard(&s, &["--", "true"]));
    assert_eq!(migrated(), 64);
    ok(&mut guard(&s, &["--", "true"]));
    assert_eq!(migrated(), 70);
    assert_eq!(fs::read(&unrelated).unwrap(), b"keep");
}

#[test]
fn conflicting_or_symlinked_history_never_grants_a_warm_budget() {
    let s = Sandbox::new();
    ok(task(&s, "2", "a").args(["--", "touch", "marker"]));
    let dir = s.0.join("cache/v1/reservations");
    let file = saved_task(&s);
    let old = dir.join(file.file_name().unwrap());
    fs::copy(&file, &old).unwrap();
    let refused = || {
        let out = task(&s, "2", "a")
            .args(["--", "touch", "started"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(!s.0.join("started").exists());
    };
    refused();
    let other = s.0.join("other");
    fs::rename(dir.join("history"), &other).unwrap();
    let outside = other.join(file.file_name().unwrap());
    let saved = fs::read(&outside).unwrap();
    std::os::unix::fs::symlink(&other, dir.join("history")).unwrap();
    refused();
    assert_eq!(fs::read(&outside).unwrap(), saved);
    assert_eq!(fs::read(&old).unwrap(), saved);
    ok(&mut guard(&s, &["--", "true"]));
}

#[test]
fn replacing_history_during_a_task_does_not_publish_success_elsewhere() {
    let s = Sandbox::new();
    let result = ok(task(&s, "2", "a").args([
        "--json",
        "--",
        "sh",
        "-c",
        "set -e; touch marker; mkdir outside; mv cache/v1/reservations/history saved; ln -s ../../../outside cache/v1/reservations/history",
    ]));
    assert!(
        text(&result.stderr)
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .any(|record| record["event"] == "rba.disk_summary" && record["history_error"] == true)
    );
    assert!(fs::read_dir(s.0.join("outside")).unwrap().next().is_none());
    let history = s.0.join("cache/v1/reservations/history");
    fs::remove_file(&history).unwrap();
    fs::rename(s.0.join("saved"), history).unwrap();
    assert_eq!(
        preview(task(&s, "2", "a"))["resources"]["cache"]["reason"],
        "no_success"
    );
}
