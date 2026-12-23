use super::*;
use std::os::unix::fs::symlink;

fn library(dir: &Path, name: &str, extra: &str) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("Cargo.toml"),format!("[package]\nname='{name}'\nversion='1.0.0'\nedition='2021'\n[features]\nopt=[]\n{extra}\n")).unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn run(){}").unwrap();
}

fn fixture(extra: &str) -> Sandbox {
    let s = Sandbox::new();
    for name in ["a", "b"] {
        let root = s.0.join(name);
        library(&root.join("one"), "first", extra);
        library(&root.join("two"), "second", "");
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nresolver='2'\nmembers=['one','two']\n",
        )
        .unwrap();
        ok(s.cmd("cargo")
            .current_dir(root)
            .args(["generate-lockfile", "--offline"]));
    }
    s
}

fn request(s: &Sandbox, root: &str) -> Command {
    s.rba(&[
        "pool",
        "check",
        "--manifest-path",
        &format!("{root}/Cargo.toml"),
    ])
}

fn row(c: &mut Command) -> Value {
    serde_json::from_slice(&ok(c).stdout).unwrap()
}

fn refused(c: &mut Command, why: &str) {
    let o = c.output().unwrap();
    assert_eq!(o.status.code(), Some(2), "{o:?}");
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["route"], "refused");
    assert_eq!(v["reason_code"], why);
    assert!(!text(&o.stdout).contains('/'));
}

#[test]
fn explicit_members_keep_local_units_distinct_and_respect_features() {
    let s = fixture("");
    refused(&mut request(&s, "a"), "trust_not_configured");
    ok(&mut s.rba(&["pool", "trust", "a", "b"]));
    for project in ["a/one", "b"] {
        let mut c = request(&s, project);
        c.args([
            "--target-dir",
            if project == "b" { "out-b" } else { "out-a" },
        ]);
        let cold = row(&mut c);
        assert_eq!(cold["rebuilt"], 2, "{cold}");
        let hot = row(&mut c);
        assert_eq!(hot["fresh"], 2);
        assert_eq!(hot["local_fresh"], 2);
        assert!(hot["probes"].is_null());
        assert_eq!(hot["rebuilt"], 0);
        assert_eq!(row(c.args(["--features", "first/opt"]))["rebuilt"], 1);
    }
    assert!(s.0.join("out-a").is_dir() && s.0.join("out-b").is_dir());
    assert!(!s.0.join("a/target").exists());
    ok(&mut s.rba(&["pool", "trust", "--off"]));
    refused(&mut request(&s, "a"), "trust_not_configured");
}

#[test]
fn ordering_changes_only_for_explicit_independent_batches() {
    let s = fixture("");
    ok(&mut s.rba(&["pool", "trust", "a", "b"]));
    let mut c = request(&s, "a");
    c.args([
        "--manifest-path",
        "b/Cargo.toml",
        "--manifest-path",
        "a/Cargo.toml",
        "--diagnose",
    ]);
    for expected in [[0, 1, 2], [0, 2, 1]] {
        let o = ok(&mut c);
        let rows: Vec<Value> = text(&o.stdout)
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(rows.len(), 3);
        for (row, i) in rows.iter().zip(expected) {
            assert_eq!(row["index"], i);
            assert!(row["lock_ms"].is_number());
            assert!(row["probes"]["hits"].is_number() || row["probe_status"] == "unknown");
        }
        c.arg("--group-independent");
    }
    assert_eq!(row(request(&s, "a").arg("--private"))["rebuilt"], 2);
}

#[test]
fn directory_replacement_and_output_redirection_fail_closed() {
    let s = fixture("");
    ok(&mut s.rba(&["pool", "trust", "a"]));
    refused(&mut request(&s, "b"), "untrusted_manifest");
    symlink(s.0.join("a"), s.0.join("alias")).unwrap();
    refused(&mut request(&s, "alias"), "untrusted_manifest");
    refused(
        request(&s, "a").args(["--target-dir", "alias/out"]),
        "unsafe_target",
    );
    refused(
        request(&s, "a").args(["--target-dir", "a/../cache/v1"]),
        "unsafe_target",
    );
    refused(
        request(&s, "a").env("CARGO_TARGET_DIR", "override"),
        "explicit_output",
    );
    refused(
        request(&s, "a").env("RUSTC_WRAPPER", "unknown"),
        "conflicting_environment",
    );
    fs::create_dir(s.0.join(".cargo")).unwrap();
    fs::write(s.0.join(".cargo/config.toml"), "[build]\njobs=8").unwrap();
    refused(&mut request(&s, "a"), "unverified_config");
    fs::rename(s.0.join("a"), s.0.join("old")).unwrap();
    fs::rename(s.0.join("b"), s.0.join("a")).unwrap();
    refused(&mut request(&s, "a"), "directory_changed");
}

#[test]
fn path_dependencies_require_explicit_identity_and_unique_source() {
    let s = fixture("");
    for (dir, dep) in [("a", "left"), ("b", "right")] {
        library(&s.0.join(dep), "third", "");
        let extra = format!("[dependencies]\nthird={{path='../../{dep}'}}");
        library(&s.0.join(dir).join("one"), "first", &extra);
        ok(s.cmd("cargo")
            .current_dir(s.0.join(dir))
            .args(["generate-lockfile", "--offline"]));
    }
    ok(&mut s.rba(&["pool", "trust", "a", "b"]));
    refused(&mut request(&s, "a"), "untrusted_path_dependency");
    ok(&mut s.rba(&["pool", "trust", "a", "b", "left", "right"]));
    assert_eq!(row(&mut request(&s, "a"))["rebuilt"], 3);
    refused(&mut request(&s, "b"), "conflicting_local_binding");
    assert_eq!(row(request(&s, "b").arg("--private"))["rebuilt"], 3);
}

#[test]
fn compiler_failure_stops_batch_and_redacts_logs() {
    let s = fixture("");
    ok(&mut s.rba(&["pool", "trust", "a", "b"]));
    fs::write(
        s.0.join("a/one/src/lib.rs"),
        "compile_error!(\"private-string\");",
    )
    .unwrap();
    let out = request(&s, "a")
        .args(["--manifest-path", "b/Cargo.toml", "--diagnose"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["reason_code"], "cargo_failed");
    assert_eq!(v["status"], out.status.code().unwrap());
    assert!(!text(&out.stdout).contains("private-string"));
    assert!(out.stderr.is_empty());
    assert!(!s.0.join("b/target").exists());
}

#[test]
fn check_pool_is_counted_by_gc_and_target_changes_rebuild_units() {
    let s = fixture("");
    ok(&mut s.rba(&["pool", "trust", "a", "b"]));
    let plain = row(&mut request(&s, "a"));
    assert_eq!(plain["rebuilt"], 2);
    let version = ok(s.cmd("rustc").arg("-vV"));
    let host = text(&version.stdout)
        .lines()
        .find_map(|s| s.strip_prefix("host: "))
        .unwrap()
        .to_owned();
    let explicit = row(request(&s, "a").args(["--target", &host, "--diagnose"]));
    assert_eq!(explicit["rebuilt"], 2);
    let info = row(&mut s.rba(&["gc", "--dry-run", "--json"]));
    assert_eq!(info["errors"], json!([]));
    assert!(info["managed_bytes"].as_u64().unwrap() > 0);
    assert_eq!(row(request(&s, "a").args(["--target", &host]))["fresh"], 2);
}

#[test]
fn waiting_check_revalidates_trust_after_a_manifest_replacement() {
    let s = fixture("");
    ok(&mut s.rba(&["pool", "trust", "a", "b"]));
    row(&mut request(&s, "a"));
    let home = s.0.join("cache/v1");
    let pin = fs::read_dir(&home)
        .unwrap()
        .map(|e| e.unwrap().path().join("check.lock"))
        .find(|p| p.is_file())
        .unwrap();
    let lock = File::open(pin).unwrap();
    lock.lock().unwrap();
    let mut checking = request(&s, "b").stdout(Stdio::piped()).spawn().unwrap();
    // b's private identity appears after metadata validation but before
    // the writer lock. Hold it across the manifest replacement.
    for _ in 0..500 {
        if fs::read_dir(&home)
            .unwrap()
            .filter(|e| e.as_ref().unwrap().path().join("workspace").is_file())
            .count()
            >= 3
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(75));
    assert!(checking.try_wait().unwrap().is_none());
    assert!(
        !s.rba(&["pool", "trust", "--off"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let path = s.0.join("b/Cargo.toml");
    fs::rename(&path, s.0.join("b/original.toml")).unwrap();
    symlink(s.0.join("a/Cargo.toml"), path).unwrap();
    lock.unlock().unwrap();
    let output = checking.wait_with_output().unwrap();
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["reason_code"], "directory_changed");
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn failed_check_cannot_publish_a_private_build_and_json_is_transparent() {
    let s = fixture("");
    ok(&mut s.rba(&["pool", "trust", "a"]));
    let file = s.0.join("a/one/src/lib.rs");
    fs::write(&file, "compile_error!(\"will fail\");").unwrap();
    let out = request(&s, "a").arg("--adaptive").output().unwrap();
    assert!(!out.status.success());
    assert!(serde_json::from_slice::<Value>(&out.stdout).unwrap()["snapshot"].is_null());
    fs::write(&file, "pub fn corrected() {}").unwrap();
    let row = row(request(&s, "a").arg("--adaptive"));
    assert_eq!(row["route"], "shared");
    let out = ok(request(&s, "a").args(["--adaptive", "--cargo-json"]));
    let rows = text(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect::<Vec<_>>();
    assert!(!rows.is_empty() && rows.iter().all(|r| r["reason"].is_string()));
    let out = request(&s, "b")
        .args(["--adaptive", "--cargo-json"])
        .output()
        .unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
}

#[cfg(target_os = "macos")]
#[test]
fn same_workspace_snapshot_is_private_and_rebuilds_only_changed_units() {
    let s = fixture("");
    ok(&mut s.rba(&["pool", "trust", "a", "b"]));
    let mut a = request(&s, "a");
    a.arg("--adaptive");
    let cold = row(&mut a);
    assert_eq!(cold["route"], "shared");
    if cold["snapshot"] == "unavailable" {
        assert_eq!(row(&mut a)["route"], "shared");
        return;
    }
    assert_eq!(cold["snapshot"], "ready");
    let mut b = request(&s, "b");
    b.arg("--adaptive");
    assert_eq!(row(&mut b)["rebuilt"], 2);
    let hot = row(&mut a);
    assert_eq!(hot["route"], "private");
    assert_eq!(hot["metadata_cached"], true);
    assert_eq!(hot["fresh"], 2);
    fs::write(s.0.join("a/one/src/lib.rs"), "pub fn changed(){}").unwrap();
    assert_eq!(row(&mut a)["rebuilt"], 1);
    assert_eq!(row(&mut b)["fresh"], 2);
    assert_eq!(row(&mut a)["fresh"], 2);
    let manifest = s.0.join("a/one/Cargo.toml");
    let mut f = fs::OpenOptions::new().append(true).open(manifest).unwrap();
    f.write_all(b"\n# input changed\n").unwrap();
    assert_eq!(row(&mut a)["metadata_cached"], false);
    assert_eq!(row(&mut a)["metadata_cached"], true);
    fs::write(s.0.join("a/Cargo.lock"), "bad lockfile").unwrap();
    refused(&mut a, "offline_metadata");
}

fn partition(s: &Sandbox) -> Command {
    let mut c = request(s, "a");
    c.args(["--adaptive", "--partition-toolchain"])
        .env_remove("CARGO_INCREMENTAL");
    c
}

#[test]
fn partition_key_is_additive_and_routes_do_not_grant_trust() {
    let s = fixture("");
    refused(&mut partition(&s), "trust_not_configured");
    ok(&mut s.rba(&["pool", "trust", "a"]));
    for args in [
        &["--toolchain-key", "../escape"][..],
        &["--incremental"],
        &["--private", "--incremental", "--partition-toolchain"],
    ] {
        assert!(
            !request(&s, "a")
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    let a = row(&mut partition(&s));
    assert_eq!(a["toolchain_cached"], false);
    assert_eq!(a["decision"], "cold_partition");
    let b = row(partition(&s).args(["--toolchain-key", "second"]));
    assert_ne!(b["partition"], a["partition"]);
    assert_eq!(b["route"], "shared");
    let path = format!("{}:{}", s.0.display(), std::env::var("PATH").unwrap());
    let again = row(partition(&s).env("PATH", path));
    assert_eq!(a["partition"], again["partition"]);
    assert_eq!(again["toolchain_cached"], true);
    assert_eq!(again["rebuilt"], 0);
    if a["snapshot"] == "ready" {
        assert_eq!(again["decision"], "private_snapshot");
        assert_eq!(again["metadata_cached"], true);
    }
    let inc = row(partition(&s).arg("--incremental"));
    assert_ne!(inc["partition"], a["partition"]);
    assert_eq!(inc["incremental"], true);
    fs::write(s.0.join("a/one/src/lib.rs"), "pub fn changed() {}").unwrap();
    assert_eq!(row(partition(&s).arg("--incremental"))["rebuilt"], 1);
    assert_eq!(row(&mut partition(&s))["rebuilt"], 1);
    assert_eq!(row(&mut partition(&s))["rebuilt"], 0);
    assert!(!again.to_string().contains('/'));
    fs::write(s.0.join("a/Cargo.lock"), "bad lockfile").unwrap();
    refused(&mut partition(&s), "offline_metadata");
    ok(&mut s.rba(&["pool", "trust", "--off"]));
    refused(&mut partition(&s), "trust_not_configured");
}

#[test]
fn rustup_proxy_changes_and_replaced_executables_invalidate_the_partition() {
    use std::os::unix::fs::PermissionsExt;
    let s = fixture("");
    ok(&mut s.rba(&["pool", "trust", "a"]));
    let dir = s.0.join("proxy");
    fs::create_dir(&dir).unwrap();
    let manager = dir.join("rustup");
    // A native argv[0] dispatcher models Rustup's linked binary.
    let source = dir.join("proxy.rs");
    fs::write(
        &source,
        r#"
fn main() {
    use std::{env, path::Path, process::Command, os::unix::process::CommandExt};
    let args: Vec<_> = env::args().collect();
    let tool = Path::new(&args[0]).file_name().unwrap();
    let root = env::var("SELECTED").unwrap();
    if tool == "rustup" {
        assert_eq!(args[1], "which");
        println!("{}/{}", root, args[2]);
    } else {
        panic!("{}", Command::new(Path::new(&root).join(tool)).args(&args[1..]).exec());
    }
}
"#,
    )
    .unwrap();
    ok(s.cmd("rustc").arg(source).arg("-o").arg(&manager));
    for name in ["cargo", "rustc"] {
        symlink(&manager, dir.join(name)).unwrap();
    }
    let path = std::env::var("PATH").unwrap();
    let mut cmd = partition(&s);
    cmd.env("PATH", format!("{}:{path}", dir.display()))
        .args(["--toolchain-key", "same"]);
    for name in ["first", "other"] {
        let folder = s.0.join(name);
        fs::create_dir(&folder).unwrap();
        for tool in ["cargo", "rustc"] {
            let launcher = folder.join(tool);
            fs::write(
                &launcher,
                format!("#!/bin/sh\nPATH='{path}' exec {tool} \"$@\"\n"),
            )
            .unwrap();
            fs::set_permissions(launcher, fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    let a = row(cmd.env("SELECTED", s.0.join("first")));
    assert_eq!(a["compiler_route"], "rustup");
    let b = row(cmd.env("SELECTED", s.0.join("other")));
    assert_ne!(a["partition"], b["partition"]);
    let again = row(cmd.env("SELECTED", s.0.join("first")));
    assert_eq!(again["partition"], a["partition"]);
    assert_eq!(again["rebuilt"], 0);
    let compiler = s.0.join("first/rustc");
    fs::OpenOptions::new()
        .append(true)
        .open(compiler)
        .unwrap()
        .write_all(b"# replacement\n")
        .unwrap();
    let changed = row(&mut cmd);
    assert_ne!(changed["partition"], a["partition"]);
    assert_eq!(changed["toolchain_cached"], false);
}

#[test]
fn partitioned_writers_and_budget_respect_leases() {
    let s = fixture("");
    ok(&mut s.rba(&["pool", "trust", "a"]));
    let child = partition(&s).stdout(Stdio::piped()).spawn().unwrap();
    let b = row(&mut partition(&s));
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let a: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(a["partition"], b["partition"]);
    assert_eq!(
        a["rebuilt"].as_u64().unwrap() + b["rebuilt"].as_u64().unwrap(),
        2
    );
    let status = row(&mut s.rba(&["status", "--json"]));
    let slot = status["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["partition"] == a["partition"])
        .unwrap();
    assert!(slot["last_used_unix"].is_number());
    let build = PathBuf::from(slot["path"].as_str().unwrap());
    let lease = File::open(build.parent().unwrap().join("workspace")).unwrap();
    lease.lock_shared().unwrap();
    File::create(build.join("fixture"))
        .unwrap()
        .set_len(4 << 20)
        .unwrap();
    let mut gc = s.rba(&["gc", "--apply", "--strict", "--json"]);
    gc.env("RBA_MAX_MIB", "1");
    assert!(
        row(&mut gc)["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["action"] == "busy")
    );
    assert!(build.is_dir());
    drop(lease);
    let _ = row(&mut gc);
    assert!(!build.is_dir());
}

#[test]
fn additional_partition_inputs_are_checked_before_use() {
    use std::os::unix::fs::PermissionsExt;
    let s = fixture("");
    ok(&mut s.rba(&["pool", "trust", "a"]));
    let host = text(&ok(s.cmd("rustc").arg("-vV")).stdout)
        .lines()
        .find_map(|l| l.strip_prefix("host: "))
        .unwrap()
        .to_owned();
    let a = row(&mut partition(&s));
    let target = row(partition(&s).args(["--target", &host]));
    assert_ne!(a["partition"], target["partition"]);
    refused(
        partition(&s)
            .arg("--incremental")
            .env("CARGO_INCREMENTAL", "0"),
        "conflicting_environment",
    );
    let wrapper = s.0.join("bin");
    fs::create_dir(&wrapper).unwrap();
    let file = wrapper.join("cargo");
    let path = std::env::var("PATH").unwrap();
    fs::write(
        &file,
        format!("#!/bin/sh\nPATH='{path}' exec cargo \"$@\"\n"),
    )
    .unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
    let mut c = partition(&s);
    c.env("PATH", format!("{}:{path}", wrapper.display()));
    for _ in 0..2 {
        let b = row(&mut c);
        assert_eq!(b["compiler_route"], "dispatcher");
        assert_eq!(b["toolchain_cached"], false);
        assert_eq!(b["metadata_cached"], false);
    }
    let dir = s.0.join("out");
    fs::create_dir(&dir).unwrap();
    symlink(s.0.join("b"), dir.join(".rba-check")).unwrap();
    refused(partition(&s).args(["--target-dir", "out"]), "unsafe_target");
}

#[test]
fn a_shell_comment_cannot_opt_into_rustup_bypass() {
    use std::os::unix::fs::PermissionsExt;
    let s = fixture("");
    ok(&mut s.rba(&["pool", "trust", "a"]));
    let bin = s.0.join("bin");
    fs::create_dir(&bin).unwrap();
    let path = std::env::var("PATH").unwrap();
    for name in ["rustup", "rustc", "cargo"] {
        let file = bin.join(name);
        fs::write(&file, format!("#!/bin/sh\n# RUSTUP_OVERRIDE_UNIX_FALLBACK_SETTINGS\nPATH='{path}' exec {name} \"$@\"\n")).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut cmd = partition(&s);
    cmd.env("PATH", format!("{}:{path}", bin.display()));
    for _ in 0..2 {
        let r = row(&mut cmd);
        assert_eq!(r["compiler_route"], "dispatcher");
        assert_eq!(r["metadata_cached"], false);
        assert_eq!(r["toolchain_cached"], false);
    }
}

#[test]
fn inherited_external_paths_are_revalidated_even_with_unchanged_lock() {
    let s = fixture("");
    for name in ["left", "right"] {
        library(&s.0.join(name), "third", "");
    }
    library(
        &s.0.join("ext/pkg"),
        "external",
        "[dependencies]\nthird.workspace=true",
    );
    let choose = |dir: &str| {
        fs::write(s.0.join("ext/Cargo.toml"),format!("[workspace]\nmembers=['pkg']\nresolver='2'\n[workspace.dependencies]\nthird={{path='../{dir}'}}\n")).unwrap()
    };
    choose("left");
    library(
        &s.0.join("a/one"),
        "first",
        "[dependencies]\nexternal={path='../../ext/pkg'}",
    );
    ok(s.cmd("cargo")
        .current_dir(s.0.join("a"))
        .args(["generate-lockfile", "--offline"]));
    let lock = s.0.join("a/Cargo.lock");
    let bytes = fs::read(&lock).unwrap();
    ok(&mut s.rba(&["pool", "trust", "a", "ext/pkg", "left"]));
    row(&mut partition(&s));
    choose("right");
    refused(&mut partition(&s), "untrusted_path_dependency");
    assert_eq!(fs::read(lock).unwrap(), bytes);
}

#[test]
fn pool_route_rechecks_ownership_when_an_ancestor_becomes_a_workspace() {
    let s = Sandbox::new();
    let parent = s.0.join("tree");
    library(&parent.join("one"), "first", "");
    library(&parent.join("two"), "second", "");
    let lock = |dir: &Path| {
        ok(s.cmd("cargo")
            .current_dir(dir)
            .args(["generate-lockfile", "--offline"]));
    };
    lock(&parent.join("one"));
    ok(&mut s.rba(&["pool", "trust", "tree/one"]));
    let mut check = request(&s, "tree/one");
    check.args(["--adaptive", "--partition-toolchain"]);
    assert_eq!(row(&mut check)["metadata_cached"], false);
    assert_eq!(row(&mut check)["metadata_cached"], true);
    fs::write(
        parent.join("Cargo.toml"),
        "[workspace]\nresolver='2'\nmembers=['one','two']\n",
    )
    .unwrap();
    lock(&parent);
    refused(&mut check, "untrusted_workspace");
}

#[test]
fn pool_route_never_treats_a_failed_private_partition_as_a_snapshot() {
    let s = fixture("");
    ok(&mut s.rba(&["pool", "trust", "a"]));
    let file = s.0.join("a/one/src/lib.rs");
    fs::write(&file, "compile_error!(\"failed private check\");").unwrap();
    let failure = request(&s, "a")
        .args(["--private", "--partition-toolchain"])
        .output()
        .unwrap();
    assert_eq!(failure.status.code(), Some(101));
    fs::write(file, "pub fn corrected() {}").unwrap();
    let cold = row(&mut partition(&s));
    assert_eq!(cold["route"], "shared");
    assert_eq!(cold["decision"], "cold_partition");
    assert_eq!(cold["metadata_cached"], false);
}

#[test]
fn partition_route_cache_always_runs_cargo_and_rechecks_inputs() {
    let s = fixture("");
    ok(&mut s.rba(&["pool", "trust", "a"]));
    let first = row(&mut partition(&s));
    let again = row(&mut partition(&s));
    assert_eq!(again["metadata_cached"], true);
    assert_eq!(again["fresh"], 2);
    if first["snapshot"] == "unavailable" {
        assert_eq!(again["route"], "shared");
        assert_eq!(again["decision"], "shared_route_cached");
    }
    let source = s.0.join("a/one/src/lib.rs");
    fs::write(&source, "compile_error!(\"changed source\");").unwrap();
    let out = partition(&s).output().unwrap();
    assert_eq!(out.status.code(), Some(101));
    let failure: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(failure["metadata_cached"], true);
    assert_eq!(failure["reason_code"], "cargo_failed");
    fs::write(source, "pub fn restored() {}").unwrap();
    let fixed = row(&mut partition(&s));
    assert_eq!(fixed["rebuilt"], 1);
    assert_eq!(fixed["fresh"], 1);
    let manifest = s.0.join("a/one/Cargo.toml");
    writeln!(
        File::options().append(true).open(manifest).unwrap(),
        "# changed input"
    )
    .unwrap();
    assert_eq!(row(&mut partition(&s))["metadata_cached"], false);
    assert_eq!(row(&mut partition(&s))["metadata_cached"], true);
    assert_eq!(
        row(partition(&s).arg("--all-features"))["metadata_cached"],
        false
    );
    fs::write(s.0.join("a/Cargo.lock"), "broken").unwrap();
    refused(&mut partition(&s), "offline_metadata");
}
