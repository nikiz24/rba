use super::*;
const MIB: u64 = 1 << 20;

fn report(command: &mut Command) -> Value {
    serde_json::from_slice(&ok(command).stdout).unwrap()
}

fn sparse(path: &Path, mb: u64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    File::create(path).unwrap().set_len(mb * MIB).unwrap();
}

fn check(s: &Sandbox, root: &Path) -> Command {
    let mut cmd = s.rba(&[
        "cargo",
        "check",
        "--offline",
        "--workspace",
        "--message-format=json",
    ]);
    cmd.current_dir(root);
    cmd
}

#[test]
fn strict_storage_persists_and_only_trims_when_that_suffices() {
    let s = Sandbox::new();
    let root = s.workspace("client");
    let mut cargo = check(&s, &root);
    ok(&mut cargo);
    let slot = s.slot(&root);
    let inc = slot.join("build/debug/incremental");
    sparse(&inc.join("padding"), 48);
    let status = report(s.rba(&["status", "--json"]).env("RBA_MAX_MIB", "32"));
    assert_eq!(status["strict"], false);
    assert!(status["remaining_over_budget_bytes"].as_u64().unwrap() >= 16 * MIB);
    assert!(status["available_bytes"].as_u64().is_some());
    assert_eq!(status["selected_bytes"], 0);
    let dry = report(
        s.rba(&["gc", "--strict", "--json"])
            .env("RBA_MAX_MIB", "32"),
    );
    assert_eq!(dry["entries"][0]["action"], "would-trim");
    assert_eq!(dry["remaining_over_budget_bytes"], 0);
    ok(&mut s.rba(&[
        "storage",
        "--strict",
        "--max-mib",
        "32",
        "--min-free-mib",
        "1",
    ]));
    assert!(inc.join("padding").exists());
    let first = ok(&mut cargo);
    assert!(text(&first.stdout).contains("\"fresh\":true"));
    assert!(!inc.exists());
    let warm = ok(&mut cargo);
    assert_eq!(text(&warm.stdout).matches("\"fresh\":true").count(), 4);
    let after = report(&mut s.rba(&["gc", "--json"]));
    assert_eq!(after["strict"], true);
    assert_eq!(after["budget_bytes"], 32 * MIB);
    assert_eq!(after["min_free_bytes"], MIB);
    assert_eq!(after["over_budget_bytes"], 0);
    assert!(after["managed_bytes"].as_u64().unwrap() > 0);
    ok(&mut s.rba(&["storage", "--reset"]));
    let reset = report(&mut s.rba(&["gc", "--json"]));
    assert_eq!(reset["strict"], false);
    assert_eq!(reset["budget_bytes"], 20 * 1024 * MIB);
    assert!(slot.join("build").is_dir());
}

#[test]
fn interrupted_data_is_visible_recoverable_and_lease_protected() {
    let s = Sandbox::new();
    let root = s.workspace("interrupted");
    ok(&mut check(&s, &root));
    let slot = s.slot(&root);
    let trash = slot.join(".collect-2112");
    fs::rename(slot.join("build"), &trash).unwrap();
    sparse(&trash.join("padding"), 7);
    let snapshot = slot.join(".snapshot-312");
    sparse(&snapshot.join("pending"), 2);
    let manual = slot.join(".snapshot-012/data");
    sparse(&manual, 1);
    #[cfg(unix)]
    std::os::unix::fs::symlink(manual.parent().unwrap(), slot.join(".snapshot-432")).unwrap();
    let keep = slot.join(".collect-manual/keep");
    sparse(&keep, 1);
    let unrelated = s.0.join("cache/v1/unrelated/.collect-123/keep");
    sparse(&unrelated, 1);
    #[cfg(unix)]
    std::os::unix::fs::symlink(keep.parent().unwrap(), slot.join(".collect-2233")).unwrap();
    let status = report(&mut s.rba(&["status", "--json"]));
    assert_eq!(status["entries"][0]["action"], "interrupted");
    assert_eq!(status["interrupted_bytes"], status["managed_bytes"]);
    assert_eq!(status["entries"].as_array().unwrap().len(), 2);
    assert!(status["managed_bytes"].as_u64().unwrap() >= 9 * MIB);
    let dry = report(&mut s.rba(&["gc", "--json", "--dry-run"]));
    assert_eq!(dry["entries"][0]["action"], "would-recover");
    assert_eq!(dry["remaining_bytes"], 0);
    assert!(trash.exists());
    let lock = File::open(slot.join("workspace")).unwrap();
    lock.lock_shared().unwrap();
    let locked = report(&mut s.rba(&["gc", "--apply", "--strict", "--json"]));
    assert_eq!(locked["entries"][0]["action"], "busy");
    assert!(trash.exists() && snapshot.exists());
    drop(lock);
    let recovered = report(&mut s.rba(&["gc", "--apply", "--json"]));
    assert_eq!(recovered["entries"][0]["action"], "recovered");
    assert!(!trash.exists());
    assert!(!snapshot.exists() && manual.is_file());
    assert!(keep.is_file() && unrelated.is_file());
    let after = report(&mut s.rba(&["gc", "--apply", "--json"]));
    assert_eq!(after["entries"], json!([]));
}

#[test]
fn daily_gc_resumes_detached_data_even_with_no_cold_builds() {
    let s = Sandbox::new();
    let root = s.workspace("recent");
    ok(&mut check(&s, &root));
    let slot = s.slot(&root);
    let abandoned = slot.join(".collect-145");
    sparse(&abandoned.join("file"), 2);
    age(&s.0.join("cache/v1/last-gc"), 2);
    ok(&mut s.rba(&["gc", "--auto"]));
    assert!(!abandoned.exists() && slot.join("build").exists());
}

#[test]
fn strict_budget_honors_running_builds_and_reports_the_gap() {
    let s = Sandbox::new();
    let root = s.workspace("busy");
    ok(&mut check(&s, &root));
    let slot = s.slot(&root);
    sparse(&slot.join("build/data"), 12);
    let lock = File::open(slot.join("workspace")).unwrap();
    lock.lock_shared().unwrap();
    let mut gc = s.rba(&["gc", "--apply", "--strict", "--json"]);
    gc.env("RBA_MAX_MIB", "1");
    let first = report(&mut gc);
    assert_eq!(first["entries"][0]["action"], "busy");
    assert!(first["remaining_over_budget_bytes"].as_u64().unwrap() > 0);
    drop(lock);
    let second = report(&mut gc);
    assert_eq!(second["remaining_over_budget_bytes"], 0);
    assert_eq!(second["entries"][0]["action"], "removed");
    assert!(!slot.join("build").exists());
}

#[test]
fn too_little_free_space_stops_both_routes_without_native_retry() {
    let s = Sandbox::new();
    let root = s.workspace("space");
    for args in [
        &["cargo", "check"][..],
        &["rtk", "cargo", "check"],
        &["test", "--affected"],
    ] {
        let out = s
            .rba(args)
            .current_dir(&root)
            .env("RBA_MIN_FREE_MIB", "1000000000")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(text(&out.stderr).contains("low disk space"));
        assert!(!root.join("target/debug").exists());
        assert!(!s.0.join("cache/v1").exists());
    }
    let status = report(
        s.rba(&["gc", "--json"])
            .env("RBA_MIN_FREE_MIB", "1000000000"),
    );
    assert!(status["free_deficit_bytes"].as_u64().unwrap() > 0);
    ok(check(&s, &root)
        .env("RBA_MIN_FREE_MIB", "1000000000")
        .env("CARGO_TARGET_DIR", s.0.join("custom")));
    assert!(s.0.join("custom/debug").exists());
}

#[test]
fn invalid_settings_cannot_change_the_previous_policy_or_delete_data() {
    let s = Sandbox::new();
    ok(&mut s.rba(&["storage", "--strict", "--max-mib", "9"]));
    for args in [
        &["storage", "--strict", "--max-mib", "0"][..],
        &[
            "storage",
            "--strict",
            "--max-mib",
            "8",
            "--min-free-mib",
            "1000000000",
        ],
        &["storage", "--strict", "--max-mib", "18446744073709551615"],
        &["gc", "--apply", "--dry-run"],
        &["status", "--apply"],
    ] {
        assert!(!s.rba(args).output().unwrap().status.success());
    }
    let view = report(&mut s.rba(&["gc", "--json"]));
    assert_eq!(view["budget_bytes"], 9 * MIB);
    let custom = report(
        s.rba(&["gc", "--json"])
            .env("RBA_STRICT", "0")
            .env("RBA_MAX_MIB", "42"),
    );
    assert_eq!(custom["budget_bytes"], 42 * MIB);
    assert_eq!(custom["strict"], false);
}

#[test]
fn invalid_slot_is_reported_and_never_adopted() {
    let s = Sandbox::new();
    let fake = s.0.join("cache/v1/0123456789abcdef");
    sparse(&fake.join(".collect-55/file"), 1);
    fs::write(fake.join("workspace"), "/fake").unwrap();
    let view = report(&mut s.rba(&["gc", "--json"]));
    assert_eq!(view["complete"], false);
    assert_eq!(view["errors"][0]["path"], json!(fake));
    let _ = s.rba(&["gc", "--apply"]).output().unwrap();
    assert!(fake.join(".collect-55/file").exists());
}

#[test]
fn oversized_new_build_does_not_evict_an_older_cache_that_fits() {
    let s = Sandbox::new();
    let small = s.workspace("small");
    let big = s.workspace("big");
    ok(&mut check(&s, &small));
    ok(&mut check(&s, &big));
    let old = s.slot(&small);
    let new = s.slot(&big);
    age(&old.join("workspace"), 2);
    sparse(&new.join("build/binary"), 40);
    ok(&mut s.rba(&["storage", "--strict", "--max-mib", "32"]));
    ok(check(&s, &big).env("RBA_AUTO_GC", "0"));
    assert!(new.join("build/binary").exists());
    ok(&mut check(&s, &big));
    assert!(old.join("build").exists());
    assert!(!new.join("build").exists());
    let warm = ok(&mut check(&s, &small));
    assert_eq!(text(&warm.stdout).matches("\"fresh\":true").count(), 4);
}

#[test]
fn failed_test_keeps_its_exit_status_even_when_cache_is_reclaimed() {
    let s = Sandbox::new();
    let root = s.workspace("failed");
    fs::write(root.join("codec/src/lib.rs"), "pub fn value()->u8{ 2 }").unwrap();
    ok(&mut s.rba(&["storage", "--strict", "--max-mib", "1"]));
    let out = s
        .rba(&["test", "--affected"])
        .current_dir(&root)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(101), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("cli_case ... FAILED"));
    assert_eq!(
        report(&mut s.rba(&["gc", "--json"]))["over_budget_bytes"],
        0
    );
}

#[test]
fn stale_estimate_cannot_evict_a_build_without_live_measurement() {
    let s = Sandbox::new();
    let a = s.workspace("a");
    let b = s.workspace("b");
    ok(&mut s.rba(&["storage", "--strict", "--max-mib", "64"]));
    ok(&mut check(&s, &a));
    let slot = s.slot(&a);
    let hint = slot.join("usage-v1");
    assert!(hint.is_file());
    fs::write(&hint, "[4294967296,0]").unwrap();
    ok(&mut check(&s, &b));
    assert!(slot.join("build").is_dir());
    assert!(s.slot(&b).join("build").is_dir());
    ok(check(&s, &a).env("RBA_STRICT", "0"));
    assert!(!hint.exists());
}

#[test]
fn space_guard_leaves_native_and_configured_paths_alone() {
    let s = Sandbox::new();
    let native = s.workspace("native");
    ok(s.cmd("cargo").current_dir(&native).arg("check"));
    ok(check(&s, &native).env("RBA_MIN_FREE_MIB", "1000000000"));
    let configured = s.workspace("configured");
    fs::create_dir(configured.join(".cargo")).unwrap();
    fs::write(
        configured.join(".cargo/config.toml"),
        "[build]\ntarget-dir='alternative'\n",
    )
    .unwrap();
    ok(check(&s, &configured).env("RBA_MIN_FREE_MIB", "1000000000"));
    assert!(configured.join("alternative/debug").exists());
    assert!(!s.slot(&native).join("build").exists());
}

#[test]
fn guard_does_not_retry_in_an_unbounded_target_on_cache_errors() {
    let s = Sandbox::new();
    let root = s.workspace("guard");
    let invalid = check(&s, &root)
        .env("RBA_HOME", "relative")
        .env("RBA_STRICT", "1")
        .output()
        .unwrap();
    assert!(!invalid.status.success());
    fs::write(s.0.join("cache"), "not a directory").unwrap();
    let result = check(&s, &root).env("RBA_STRICT", "1").output().unwrap();
    assert!(!result.status.success());
    assert!(!root.join("target/debug").exists());
    ok(&mut check(&s, &root));
    assert!(root.join("target/debug").exists());
}

#[test]
fn strict_preview_defers_busy_bytes_instead_of_discarding_other_projects() {
    let s = Sandbox::new();
    let idle = s.workspace("idle");
    let active = s.workspace("active");
    ok(&mut check(&s, &idle));
    ok(&mut check(&s, &active));
    let idle = s.slot(&idle);
    let active = s.slot(&active);
    sparse(&active.join("build/output"), 48);
    sparse(&idle.join("build/output"), 8);
    age(&idle.join("workspace"), 3);
    let lock = File::open(active.join("workspace")).unwrap();
    lock.lock_shared().unwrap();
    for args in [
        &["gc", "--strict", "--json"][..],
        &["gc", "--strict", "--json", "--apply"],
    ] {
        let view = report(s.rba(args).env("RBA_MAX_MIB", "32"));
        assert!(view["remaining_over_budget_bytes"].as_u64().unwrap() > 0);
        assert_eq!(view["selected_bytes"], 0);
    }
    drop(lock);
    let view = report(
        s.rba(&["gc", "--strict", "--json", "--apply"])
            .env("RBA_MAX_MIB", "32"),
    );
    assert_eq!(view["remaining_over_budget_bytes"], 0);
    assert!(!active.join("build").exists());
    assert!(idle.join("build/output").is_file());
}

#[test]
fn strict_gc_trims_only_the_required_profiles_and_reuses_compiled_outputs() {
    let s = Sandbox::new();
    let root = s.workspace("profiles");
    File::options()
        .append(true)
        .open(root.join("Cargo.toml"))
        .unwrap()
        .write_all(b"\n[profile.quick]\ninherits='dev'\nincremental=true\n")
        .unwrap();
    let mut check = s.rba(&["cargo", "check", "--profile=quick", "--message-format=json"]);
    check.current_dir(&root);
    ok(&mut check);
    let build = s.slot(&root).join("build");
    let quick = build.join("quick/incremental");
    let debug = build.join("debug/incremental");
    // Let the actual toolchain supply both layouts and lock markers.
    let version = ok(s.cmd("rustc").arg("-vV"));
    let host = text(&version.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("host: "))
        .unwrap()
        .to_owned();
    let mut target = s.rba(&["cargo", "check", "--target", &host, "--message-format=json"]);
    target.current_dir(&root);
    ok(&mut target);
    let cross = build.join(&host).join("debug/incremental");
    sparse(&quick.join("large"), 18);
    sparse(&debug.join("mid"), 12);
    sparse(&cross.join("small"), 6);
    let gc = |limit: u64, apply: bool| {
        let mut cmd = s.rba(&["gc", "--strict", "--json"]);
        cmd.env("RBA_MAX_MIB", limit.to_string());
        if apply {
            cmd.arg("--apply");
        }
        report(&mut cmd)
    };
    let total = gc(4096, false)["managed_bytes"].as_u64().unwrap() / MIB;
    let moderate = gc(total - 21, false);
    let paths = &moderate["entries"][0]["trim_paths"];
    assert_eq!(
        paths,
        &json!([
            quick.strip_prefix(&build).unwrap(),
            cross.strip_prefix(&build).unwrap()
        ])
    );
    let preview = gc(total - 4, false);
    assert!((6 * MIB..12 * MIB).contains(&preview["selected_bytes"].as_u64().unwrap()));
    let entry = &preview["entries"][0];
    assert_eq!(entry["action"], "would-trim");
    assert_eq!(
        entry["trim_paths"],
        json!([cross.strip_prefix(&build).unwrap()])
    );
    let apply = gc(total - 4, true);
    assert_eq!(apply["entries"][0]["trim_paths"], entry["trim_paths"]);
    assert!(!cross.exists() && debug.exists() && quick.exists());
    let preview = gc(total - 33, false);
    assert_eq!(
        preview["entries"][0]["trim_paths"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let result = gc(total - 33, true);
    assert_eq!(result["entries"][0]["action"], "trimmed");
    assert_eq!(result["selected_bytes"], preview["selected_bytes"]);
    assert!(!quick.exists() && !debug.exists());
    for cmd in [&mut check, &mut target] {
        let output = ok(cmd);
        let stdout = text(&output.stdout);
        assert!(stdout.contains("\"fresh\":true") && !stdout.contains("\"fresh\":false"));
    }
}

#[test]
fn unknown_or_nested_incremental_paths_are_not_trim_candidates() {
    let s = Sandbox::new();
    let root = s.workspace("nested");
    ok(&mut check(&s, &root));
    let build = s.slot(&root).join("build");
    let gc = || report(&mut s.rba(&["gc", "--strict", "--json"]));
    let before = gc()["entries"][0]["incremental_bytes"].as_u64().unwrap();
    for path in [
        "debug/build/incremental",
        "debug/build/dep/out/incremental",
        "custom/extra/incremental",
        "custom/build/incremental",
        "without-lock/incremental",
    ] {
        sparse(&build.join(path).join("keep"), 2);
    }
    for name in ["old", "output", "old/build"] {
        let dir = build.join(name);
        sparse(&dir.join("incremental/keep"), 2);
        File::create(dir.join(".cargo-lock")).unwrap();
    }
    // A lock on its own does not distinguish build and final-output
    // directories. A nested build directory must also be left alone.
    fs::create_dir(build.join("old/deps")).unwrap();
    fs::create_dir(build.join("old/build/deps")).unwrap();
    fs::create_dir(build.join("old/build/.fingerprint")).unwrap();
    for path in ["debug/build", "custom", "custom/build"] {
        File::create(build.join(path).join(".cargo-build-lock")).unwrap();
    }
    #[cfg(unix)]
    {
        let outside = s.0.join("outside");
        sparse(&outside.join("keep"), 2);
        std::os::unix::fs::symlink(&outside, build.join("old/.fingerprint")).unwrap();
        std::os::unix::fs::symlink(&outside, build.join("custom/incremental")).unwrap();
        std::os::unix::fs::symlink(
            outside.join("keep"),
            build.join("without-lock/.cargo-build-lock"),
        )
        .unwrap();
    }
    assert_eq!(gc()["entries"][0]["incremental_bytes"], before);
}

#[cfg(unix)]
#[test]
fn cargo_still_owns_the_build_after_the_proxy_is_killed() {
    let s = Sandbox::new();
    let root = s.workspace("orphan");
    let pkg = root.join("codec");
    fs::write(
        pkg.join("build.rs"),
        r#"fn main() {
            std::fs::write("ready", "").unwrap();
            let start = std::time::Instant::now();
            while !std::path::Path::new("go").exists() {
                assert!(start.elapsed().as_secs() < 20);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            println!("cargo:rerun-if-changed=build.rs");
        }"#,
    )
    .unwrap();
    let mut child = check(&s, &root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    while !pkg.join("ready").is_file() {
        assert!(child.try_wait().unwrap().is_none());
        assert!(start.elapsed().as_secs() < 20);
        std::thread::sleep(Duration::from_millis(10));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    // The real build script can be smaller than 1 MiB on some toolchains.
    sparse(&s.slot(&root).join("build/non-incremental-padding"), 2);
    let mut apply = s.rba(&["gc", "--apply", "--strict", "--json"]);
    apply.env("RBA_MAX_MIB", "1");
    let mut doctor = s.rba(&["doctor", "--json"]);
    doctor.current_dir(&root);
    let in_use = report(&mut doctor);
    let busy = apply.output().unwrap();
    fs::write(pkg.join("go"), "").unwrap();
    // Cargo inherited the pipes. Read to EOF to wait for it to finish.
    let output = child.wait_with_output().unwrap();
    assert_eq!(in_use["cache_busy"], true);
    assert_eq!(report(&mut doctor)["cache_busy"], false);
    assert!(busy.status.success(), "{}", text(&busy.stderr));
    let view: Value = serde_json::from_slice(&busy.stdout).unwrap();
    assert!(view["over_budget_bytes"].as_u64().unwrap() >= MIB);
    assert_eq!(view["entries"][0]["action"], "busy", "{view}");
    assert_eq!(view["selected_bytes"], 0);
    assert!(
        text(&output.stdout).contains("\"success\":true"),
        "{}",
        text(&output.stderr)
    );
    let warm = ok(&mut check(&s, &root));
    assert!(!text(&warm.stdout).contains("\"fresh\":false"));
    assert_eq!(report(&mut apply)["entries"][0]["action"], "removed");
}

#[test]
fn budget_only_evicts_the_oldest_crate_caches_needed_in_one_profile() {
    let s = Sandbox::new();
    let root = s.workspace("many");
    let mut cmd = check(&s, &root);
    cmd.env("CARGO_INCREMENTAL", "1");
    ok(&mut cmd);
    let build = s.slot(&root).join("build");
    let inc = build.join("debug/incremental");
    let mut dirs = fs::read_dir(&inc)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect::<Vec<_>>();
    dirs.sort();
    assert_eq!(dirs.len(), 4);
    for dir in dirs.iter().rev() {
        sparse(&dir.join("pad"), 4);
        // Touch in reverse name order. Some filesystems coalesce timestamps.
        std::thread::sleep(Duration::from_millis(10));
    }
    dirs.sort_by_cached_key(|d| {
        std::cmp::Reverse((d.metadata().unwrap().modified().unwrap(), d.clone()))
    });
    let total = report(&mut s.rba(&["gc", "--json"]))["managed_bytes"]
        .as_u64()
        .unwrap();
    let budget = total / MIB - 6;
    let mut gc = s.rba(&["gc", "--strict", "--json"]);
    gc.env("RBA_MAX_MIB", budget.to_string());
    let preview = report(&mut gc);
    let expected = json!([
        dirs[3].strip_prefix(&build).unwrap(),
        dirs[2].strip_prefix(&build).unwrap()
    ]);
    assert_eq!(preview["entries"][0]["trim_paths"], expected);
    assert!(dirs.iter().all(|d| d.is_dir()));
    assert!(preview["selected_bytes"].as_u64().unwrap() < 10 * MIB);
    let applied = report(gc.arg("--apply"));
    assert_eq!(applied["entries"][0]["trim_paths"], expected);
    assert_eq!(applied["remaining_over_budget_bytes"], 0);
    assert_eq!(applied["selected_bytes"], preview["selected_bytes"]);
    for (i, dir) in dirs.iter().enumerate() {
        assert_eq!(dir.is_dir(), i < 2);
    }
    let current = report(&mut s.rba(&["gc", "--json"]));
    assert_eq!(current["managed_bytes"], applied["remaining_bytes"]);
    assert_eq!(
        text(&ok(&mut cmd).stdout).matches("\"fresh\":true").count(),
        4
    );
    fs::write(root.join("other/src/lib.rs"), "pub fn value()->u8{ 3 }").unwrap();
    let edited = ok(&mut cmd);
    assert_eq!(text(&edited.stdout).matches("\"fresh\":false").count(), 1);
}

#[test]
fn orphaned_target_locks_protect_the_pool_without_evicting_other_projects() {
    let s = Sandbox::new();
    let idle = s.workspace("retain");
    let active = s.workspace("orphaned-target");
    ok(&mut check(&s, &idle));
    ok(&mut check(&s, &active));
    let cold = s.slot(&idle);
    let busy = s.slot(&active);
    age(&cold.join("workspace"), 3);
    sparse(&cold.join("build/data"), 4);
    let target = busy.join("build/target-triple/custom");
    sparse(&target.join("data"), 10);
    let mut gc = s.rba(&["gc", "--strict", "--json", "--apply"]);
    gc.env("RBA_MAX_MIB", "12");
    for name in [".cargo-build-lock", ".cargo-lock"] {
        let lock = File::create(target.join(name)).unwrap();
        lock.lock().unwrap();
        let view = report(&mut gc);
        assert_eq!(view["selected_bytes"], 0, "{view}");
        assert!(
            view["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["action"] == "busy")
        );
        assert!(cold.join("build/data").is_file());
        assert!(target.join("data").is_file());
    }
    assert_eq!(report(&mut gc)["remaining_over_budget_bytes"], 0);
}

#[cfg(unix)]
#[test]
fn lock_and_incremental_symlinks_never_authorize_deletion_outside_the_slot() {
    let s = Sandbox::new();
    let root = s.workspace("links");
    ok(&mut check(&s, &root));
    let build = s.slot(&root).join("build");
    let outside = s.0.join("external");
    sparse(&outside.join("keep"), 10);
    let marker = build.join("untrusted/.cargo-lock");
    fs::create_dir(marker.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(outside.join("keep"), &marker).unwrap();
    let inc = build.join("debug/incremental");
    fs::create_dir_all(&inc).unwrap();
    std::os::unix::fs::symlink(&outside, inc.join("user-0000000000000")).unwrap();
    sparse(&inc.join("old-0000000000001/pad"), 8);
    let mut apply = s.rba(&["gc", "--apply", "--strict", "--json"]);
    apply.env("RBA_MAX_MIB", "4");
    let protected = report(&mut apply);
    assert_eq!(protected["entries"][0]["action"], "busy");
    assert!(protected["managed_bytes"].as_u64().unwrap() < 10 * MIB);
    assert!(inc.is_dir());
    fs::remove_file(marker).unwrap();
    let clean = report(&mut apply);
    assert_eq!(clean["entries"][0]["action"], "trimmed");
    assert_eq!(
        clean["entries"][0]["trim_paths"],
        json!(["debug/incremental"])
    );
    assert!(outside.join("keep").is_file());
}

// Request space above the current reading without filling the test machine.
// Keep a small real file outside managed caches even on a nearly empty tmpfs.
fn high_goal(s: &Sandbox) -> String {
    fs::write(s.0.join("unmanaged"), vec![0x5a; 4 * MIB as usize]).unwrap();
    let stats = fs2::statvfs(&s.0).unwrap();
    let capacity = stats
        .total_space()
        .saturating_sub(stats.free_space().saturating_sub(stats.available_space()));
    (stats.available_space() / MIB + 256)
        .min(capacity / MIB - 1)
        .to_string()
}

#[test]
fn storage_snapshot_needs_no_cargo_build_or_cache_scan() {
    let s = Sandbox::new();
    let mut query = s.rba(&["storage", "--json"]);
    query
        .env("PATH", "")
        .env("CARGO_TARGET_DIR", "elsewhere")
        .env("CARGO_BUILD_BUILD_DIR", "intermediates");
    let info = report(&mut query);
    assert_eq!(info["complete"], true, "{info}");
    let dirs = &info["locations"];
    for role in ["cache", "cargo_home", "project", "temp", "target", "build"] {
        assert!(dirs[role]["available_bytes"].is_u64(), "{info}");
        assert!(dirs[role]["total_bytes"].is_u64());
    }
    assert_eq!(
        dirs["target"]["path"],
        json!(s.0.canonicalize().unwrap().join("elsewhere"))
    );
    #[cfg(unix)]
    assert_eq!(dirs["project"]["same_filesystem_as_cache"], true);
    assert_eq!(info["free_deficit_bytes"], 0);
    assert!(!s.0.join("cache").exists());
    assert!(!s.0.join("elsewhere").exists());
    assert!(info.get("entries").is_none());
    let limit = high_goal(&s);
    let low = report(query.env("RBA_MIN_FREE_MIB", &limit));
    assert_eq!(low["pressure"], "critical");
    assert!(low["free_deficit_bytes"].as_u64().unwrap() > 0);
    assert_eq!(
        low["preview_command"],
        json!(["rba", "gc", "--aggressive", "--json"])
    );
    assert!(!s.0.join("cache").exists());
    let blocked = report(query.env("RBA_MIN_FREE_MIB", "1000000000"));
    assert_eq!(blocked["preview_command"], Value::Null);
    assert_eq!(blocked["pressure"], "critical");
}

#[test]
fn aggressive_goal_is_one_shot_and_never_evicts_after_the_goal_is_met() {
    let s = Sandbox::new();
    let root = s.workspace("old");
    ok(&mut check(&s, &root));
    let slot = s.slot(&root);
    age(&slot.join("workspace"), 30);
    sparse(&slot.join("build/data"), 2);
    let trash = slot.join(".collect-6842");
    sparse(&trash.join("interrupted"), 1);
    let result = report(
        s.rba(&[
            "gc",
            "--aggressive",
            "--min-free-mib",
            "1",
            "--apply",
            "--json",
        ])
        .env("RBA_MAX_MIB", "1"),
    );
    assert_eq!(result["target_met"], true);
    assert_eq!(result["strategy"], "free_space");
    assert_eq!(result["selected_bytes"], 0);
    assert!(result["remaining_over_budget_bytes"].as_u64().unwrap() > 0);
    assert!(slot.join("build/data").exists() && trash.is_dir());
    let policy = report(&mut s.rba(&["storage", "--json"]));
    assert_eq!(policy["min_free_bytes"], 0);
    assert_eq!(policy["strict"], false);
    assert!(!s.0.join("cache/v1/storage.json").exists());
}

#[test]
fn aggressive_recovery_can_act_under_budget_and_still_respects_locks() {
    let s = Sandbox::new();
    let root = s.workspace("recent");
    ok(&mut check(&s, &root));
    let slot = s.slot(&root);
    let goal = high_goal(&s);
    let limit = goal.parse::<u64>().unwrap() * MIB;
    let advisory = (fs2::statvfs(&s.0).unwrap().total_space() / 10).min(4096 * MIB);
    let low = report(
        s.rba(&["gc", "--aggressive", "--json"])
            .env("RBA_MIN_FREE_MIB", "1"),
    );
    assert_eq!(low["target_free_bytes"], advisory.max(MIB));
    let normal = report(
        s.rba(&["gc", "--strict", "--json"])
            .env("RBA_MIN_FREE_MIB", &goal),
    );
    assert_eq!(normal["selected_bytes"], 0);
    assert!(normal["free_deficit_bytes"].as_u64().unwrap() > 0);
    let mut collect = s.rba(&["gc", "--aggressive", "--json"]);
    collect.env("RBA_MIN_FREE_MIB", &goal);
    let plan = report(&mut collect);
    assert_eq!(plan["target_free_bytes"], limit.max(advisory));
    assert_eq!(plan["over_budget_bytes"], 0);
    assert_eq!(plan["entries"][0]["action"], "would-remove");
    assert!(plan["estimated_shortfall_bytes"].as_u64().unwrap() > 0);
    let lock = File::open(slot.join("workspace")).unwrap();
    lock.lock_shared().unwrap();
    let locked = collect.arg("--apply").output().unwrap();
    assert_eq!(locked.status.code(), Some(2));
    let detail: Value = serde_json::from_slice(&locked.stdout).unwrap();
    assert_eq!(detail["entries"][0]["action"], "busy");
    assert_eq!(detail["target_met"], false);
    assert!(slot.join("build").exists());
    drop(lock);
    let out = collect.output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let after: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(after["entries"][0]["action"], "removed");
    assert_eq!(after["target_met"], false);
    assert!(after["target_deficit_bytes"].as_u64().unwrap() > 0);
    assert!(s.0.join("unmanaged").exists());
    assert!(root.join("Cargo.toml").exists());
}

#[cfg(unix)]
#[test]
fn sparse_incremental_estimate_cannot_hide_a_deficit_or_trigger_extra_evictions() {
    let s = Sandbox::new();
    let a = s.workspace("first");
    let b = s.workspace("second");
    ok(&mut check(&s, &a));
    ok(&mut check(&s, &b));
    let first = s.slot(&a);
    let second = s.slot(&b);
    age(&first.join("workspace"), 2);
    let sparse_file = first.join("build/debug/incremental/pad");
    sparse(&sparse_file, 512);
    let goal = high_goal(&s);
    let mut cmd = s.rba(&["gc", "--json", "--min-free-mib", &goal, "--aggressive"]);
    let plan = report(&mut cmd);
    assert!(plan["estimated_shortfall_bytes"].as_u64().unwrap() > 0);
    assert_eq!(plan["entries"][0]["action"], "would-trim");
    assert!(sparse_file.exists());
    let out = cmd.arg("--apply").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let applied: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(applied["target_met"], false);
    assert_eq!(applied["entries"][0]["action"], "trimmed");
    assert_eq!(applied["entries"][1]["action"], "keep");
    assert!(!sparse_file.exists());
    assert!(first.join("build").exists() && second.join("build").exists());
}

#[test]
fn invalid_free_space_goals_never_collect() {
    let s = Sandbox::new();
    let root = s.workspace("reject");
    ok(&mut check(&s, &root));
    let slot = s.slot(&root);
    age(&slot.join("workspace"), 30);
    for flags in [
        &["--min-free-mib", "3"][..],
        &["--aggressive", "--min-free-mib", "0"],
        &["--aggressive", "--min-free-mib", "18446744073709551615"],
        &["--aggressive", "--min-free-mib", "1000000000"],
        &["--aggressive", "--min-free-mib", "1"],
        &["--aggressive", "--min-free-mib"],
        &["--aggressive", "--strict"],
        &["--aggressive", "--aggressive"],
        &["--aggressive", "--dry-run"],
    ] {
        let out = s
            .rba(&["gc", "--json", "--apply"])
            .args(flags)
            .env("RBA_MIN_FREE_MIB", "2")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{flags:?}");
        assert!(out.stdout.is_empty());
        assert!(slot.join("build").is_dir());
    }
}

#[test]
fn session_warns_under_pressure_without_changing_cache_or_build_policy() {
    let s = Sandbox::new();
    let dir = s.workspace("pressure");
    let reserve = high_goal(&s);
    let mut child = s
        .rba(&["hook", "session"])
        .env("RBA_MIN_FREE_MIB", &reserve)
        .env("PATH", "")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(
        child.stdin.take().unwrap(),
        &json!({"hook_event_name":"SessionStart","cwd":dir}),
    )
    .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let hint = text(&out.stdout);
    assert!(hint.contains("Disk critical (cache"));
    assert!(hint.contains("rba storage --json") && hint.contains("rba gc --aggressive --json"));
    assert!(!hint.contains("--apply"));
    assert!(!s.0.join("cache").exists());
    // A regular Cargo invocation is unaffected by this session-only reading.
    ok(&mut check(&s, &dir));
}

#[cfg(unix)]
#[test]
fn inaccessible_location_is_not_reported_as_healthy() {
    let s = Sandbox::new();
    let loop_path = s.0.join("loop");
    std::os::unix::fs::symlink(&loop_path, &loop_path).unwrap();
    let info = report(
        s.rba(&["storage", "--json"])
            .env("CARGO_TARGET_DIR", loop_path),
    );
    assert_eq!(info["complete"], false);
    assert_eq!(info["locations"]["target"]["pressure"], "unknown");
    assert_eq!(info["locations"]["target"]["available_bytes"], Value::Null);
    assert_eq!(
        info["locations"]["target"]["same_filesystem_as_cache"],
        Value::Null
    );
    assert_ne!(info["pressure"], "ok");
}

#[cfg(unix)]
#[test]
fn preview_deducts_links_outside_selection_and_counts_internal_links_once() {
    use std::os::unix::fs::MetadataExt;
    let s = Sandbox::new();
    let root = s.workspace("mobile");
    ok(&mut check(&s, &root));
    let slot = s.slot(&root);
    let build = slot.join("build");
    fs::remove_dir_all(&build).unwrap();
    fs::create_dir(&build).unwrap();
    let artifact = build.join("libcore.a");
    fs::write(&artifact, vec![1u8; 2 * MIB as usize]).unwrap();
    fs::hard_link(&artifact, root.join("final.a")).unwrap();
    let cache = build.join("cached");
    fs::write(&cache, vec![3u8; 16384]).unwrap();
    fs::hard_link(&cache, build.join("cached-copy")).unwrap();
    let allocated = cache.metadata().unwrap().blocks() * 512;
    let linked = artifact.metadata().unwrap().blocks() * 512;
    age(&slot.join("workspace"), 30);
    let preview = report(&mut s.rba(&["gc", "--json"]));
    assert_eq!(preview["selected_bytes"], 2 * MIB + 2 * 16384);
    assert_eq!(preview["selected_allocated_bytes"], allocated + linked);
    assert_eq!(preview["retained_hardlink_bytes"], linked);
    assert_eq!(preview["estimated_reclaimable_bytes"], allocated);
    ok(&mut s.rba(&["gc", "--apply"]));
    assert_eq!(root.join("final.a").metadata().unwrap().len(), 2 * MIB);
}

#[cfg(unix)]
#[test]
fn status_unions_external_paths_skips_symlinks_and_cannot_grant_gc() {
    use std::os::unix::fs::{MetadataExt, symlink};
    let s = Sandbox::new();
    let sub = s.0.join("web/node_modules");
    fs::create_dir_all(&sub).unwrap();
    let module = sub.join("module.js");
    fs::write(&module, vec![4u8; 8192]).unwrap();
    fs::hard_link(&module, s.0.join("web/store")).unwrap();
    symlink(&s.0, sub.join("escape")).unwrap();
    let out = report(&mut s.rba(&[
        "status",
        "--json",
        "--path",
        "web/node_modules",
        "--path",
        "web",
        "--path",
        "./web",
    ]));
    assert_eq!(out["complete"], true, "{out}");
    assert_eq!(out["read_only"].as_array().unwrap().len(), 2);
    assert_eq!(out["usage"]["logical_bytes"], 16384);
    assert_eq!(
        out["usage"]["allocated_bytes"],
        module.metadata().unwrap().blocks() * 512
    );
    assert_eq!(out["managed_bytes"], 0);
    let out = report(&mut s.rba(&[
        "status",
        "--json",
        "--path",
        "web/node_modules/escape/web",
        "--path",
        "missing",
    ]));
    assert_eq!(out["complete"], false);
    assert_eq!(out["usage"]["errors"].as_array().unwrap().len(), 2);
    assert!(out["usage"]["allocated_bytes"].is_null());
    assert!(
        !s.rba(&["gc", "--apply", "--path", "web"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!s.0.join("cache").exists());
    assert_eq!(fs::read_dir(sub).unwrap().count(), 2);
}
