use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, SystemTime},
};

const RBA: &str = env!("CARGO_BIN_EXE_rba");

#[path = "cli/agents.rs"]
mod agents;
#[path = "cli/alerts.rs"]
mod alerts;
#[path = "cli/apps.rs"]
mod apps;
#[path = "cli/compat.rs"]
mod compat;
#[path = "cli/editor.rs"]
mod editor;
#[cfg(unix)]
#[path = "cli/guard.rs"]
mod guard;
#[path = "cli/reuse.rs"]
mod reuse;
#[path = "cli/storage.rs"]
mod storage;
#[path = "cli/ui.rs"]
mod ui;

#[cfg(unix)]
#[path = "cli/sharing.rs"]
mod sharing;

#[cfg(unix)]
#[path = "cli/pool.rs"]
mod pool;
#[cfg(unix)]
#[path = "cli/resources.rs"]
mod resources;

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static INDEX: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rba-test-{}-{}",
            std::process::id(),
            INDEX.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir.canonicalize().unwrap())
    }

    fn cmd(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.current_dir(&self.0)
            .env("RBA_HOME", self.0.join("cache"))
            .env("CODEX_HOME", self.0.join("codex"))
            .env("CARGO_HOME", self.0.join("cargo-home"))
            .env("CARGO_NET_OFFLINE", "true")
            .env("GIT_CONFIG_GLOBAL", self.0.join("empty-config"))
            .env("GIT_CONFIG_NOSYSTEM", "1");
        for var in [
            "RBA_AUTO_GC",
            "RBA_TRACE",
            "RBA_GUARD_TOKEN",
            "RBA_MANIFEST_PRIVATE",
            "RBA_DISK_ALERTS",
            "RBA_JOBS",
            "CARGO_BUILD_JOBS",
            "CARGO_MAKEFLAGS",
            "MAKEFLAGS",
            "RUST_TEST_THREADS",
            "RBA_MAX_GIB",
            "RBA_MAX_MIB",
            "RBA_MAX_AGE_DAYS",
            "RBA_STRICT",
            "RBA_MIN_FREE_MIB",
            "RUSTC_WRAPPER",
            "RUSTC_WORKSPACE_WRAPPER",
            "CARGO_BUILD_RUSTC_WRAPPER",
            "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
            "CARGO_TARGET_DIR",
            "CARGO_BUILD_BUILD_DIR",
            "CARGO_BUILD_TARGET_DIR",
            "CARGO_BUILD_TARGET",
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
        ] {
            cmd.env_remove(var);
        }
        cmd
    }

    fn rba(&self, args: &[&str]) -> Command {
        let mut command = self.cmd(RBA);
        command.args(args);
        command
    }

    fn workspace(&self, name: &str) -> PathBuf {
        let root = self.0.join(name);
        fs::create_dir(&root).unwrap();
        fs::write(root.join(".gitignore"), "/target/\n").unwrap();
        fs::write(
            root.join("Cargo.toml"),
            r#"[workspace]
resolver = "2"
members = ["codec", "service", "cli", "other"]
"#,
        )
        .unwrap();
        for (pkg, dep, function) in [
            ("codec", "", "pub fn value() -> u8 { 1 }"),
            (
                "service",
                "codec",
                "pub fn value() -> u8 { codec::value() }",
            ),
            (
                "cli",
                "service",
                "pub fn value() -> u8 { service::value() }",
            ),
            ("other", "", "pub fn value() -> u8 { 1 }"),
        ] {
            let dir = root.join(pkg);
            fs::create_dir_all(dir.join("src")).unwrap();
            let mut manifest =
                format!("[package]\nname = {pkg:?}\nversion = \"0.1.0\"\nedition = \"2021\"\n");
            if !dep.is_empty() {
                manifest.push_str(&format!(
                    "[dependencies]\n{dep} = {{ path = \"../{dep}\" }}\n"
                ));
            }
            fs::write(dir.join("Cargo.toml"), manifest).unwrap();
            let check = if pkg == "cli" {
                "assert_eq!(value(), 1)"
            } else {
                "assert!(value() > 0)"
            };
            fs::write(
                dir.join("src/lib.rs"),
                format!("{function}\n#[test] fn {pkg}_case() {{ {check} }}\n"),
            )
            .unwrap();
        }
        ok(self
            .cmd("cargo")
            .current_dir(&root)
            .arg("generate-lockfile"));
        ok(self.cmd("git").current_dir(&root).args(["init", "-q"]));
        ok(self.cmd("git").current_dir(&root).args(["add", "."]));
        commit(self, &root);
        root
    }

    fn slot(&self, project: &Path) -> PathBuf {
        let mut slots = self.slots(project);
        assert_eq!(slots.len(), 1, "expected one generation for {project:?}");
        slots.pop().unwrap()
    }

    fn slots(&self, project: &Path) -> Vec<PathBuf> {
        let root = project.canonicalize().unwrap();
        fs::read_dir(self.0.join("cache/v1"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                fs::read_to_string(p.join("workspace"))
                    .ok()
                    .as_deref()
                    .and_then(|o| {
                        o.strip_prefix("private:")?
                            .split_once(':')
                            .map(|(_, path)| path)
                    })
                    == root.to_str()
            })
            .collect()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn commit(s: &Sandbox, root: &Path) {
    ok(s.cmd("git").current_dir(root).args([
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.org",
        "commit",
        "-qam",
        "change",
    ]));
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn ok(command: &mut Command) -> Output {
    let out = command.output().unwrap();
    assert!(
        out.status.success(),
        "{:?} {:?} exited with {}\n{}\n{}",
        command.get_program(),
        command.get_args().collect::<Vec<_>>(),
        out.status,
        text(&out.stderr),
        text(&out.stdout)
    );
    out
}

fn age(path: &Path, days: u64) {
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(days * 86400))
        .unwrap();
}

#[test]
fn affected_finds_transitive_regression_and_reuses_compilation() {
    let s = Sandbox::new();
    let root = s.workspace("project");
    let codec = root.join("codec/src/lib.rs");
    let initial = fs::read_to_string(&codec).unwrap();
    fs::write(&codec, format!("{initial}\n")).unwrap();
    let preview = ok(s.rba(&["plan", "--json"]).current_dir(&root));
    let plan: Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(plan["scope"], "packages");
    assert_eq!(plan["changed_packages"], json!(["codec"]));
    assert_eq!(
        plan["selected_packages"],
        json!(["cli", "codec", "service"])
    );
    let mut run = s.rba(&["test", "--affected"]);
    run.current_dir(root.join("service"));
    for warm in [false, true] {
        let out = ok(&mut run);
        println!("{}{}", text(&out.stdout), text(&out.stderr));
        assert!(text(&out.stdout).contains("cargo test -p cli -p codec -p service"));
        assert!(text(&out.stdout).contains("test cli_case ... ok"));
        assert!(!text(&out.stdout).contains("other_case"));
        assert_eq!(text(&out.stderr).contains(", 0 rebuilt,"), warm);
    }
    fs::write(codec, initial.replace("{ 1 }", "{ 22 }")).unwrap();
    ok(s.rba(&["cargo", "test", "-p", "codec"]).current_dir(&root));
    let fail = run.output().unwrap();
    assert_eq!(fail.status.code(), Some(101));
    assert!(text(&fail.stdout).contains("cli_case ... FAILED"));
}

#[test]
fn single_package_plan_works_without_other_platform_crates() {
    let s = Sandbox::new();
    let root = s.0.join("single");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir(root.join("tests")).unwrap();
    fs::write(root.join("src/lib.rs"), "").unwrap();
    fs::write(
        root.join("Cargo.toml"),
        r#"[package]
name = "single"
version = "0.1.0"
edition = "2021"

[target.'cfg(target_os = "none")'.dependencies]
unavailable_offline = "1"
"#,
    )
    .unwrap();
    let lock = root.join("Cargo.lock");
    fs::write(&lock, "version = 4\n").unwrap();
    ok(s.cmd("git").current_dir(&root).args(["init", "-q"]));
    ok(s.cmd("git").current_dir(&root).args(["add", "."]));
    commit(&s, &root);
    let plan = || {
        let out = ok(s.rba(&["plan", "--json"]).current_dir(&root));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["command"].clone()
    };
    fs::write(root.join("tests/smoke.rs"), "").unwrap();
    let view = ok(s.rba(&["plan", "--json"]).current_dir(&root));
    let single: Value = serde_json::from_slice(&view.stdout).unwrap();
    assert_eq!(single["scope"], "packages");
    assert_eq!(single["changed_packages"], json!(["single"]));
    assert_eq!(single["selected_packages"], json!(["single"]));
    assert_eq!(plan(), json!(["cargo", "test", "-p", "single"]));
    fs::write(root.join("src/lib.rs"), "pub fn edit() {}").unwrap();
    assert_eq!(plan(), json!(["cargo", "test", "-p", "single"]));
    assert_eq!(fs::read_to_string(lock).unwrap(), "version = 4\n");
}

#[test]
fn changes_in_a_workspace_root_package_still_reach_consumers() {
    let s = Sandbox::new();
    let root = s.workspace("project");
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "").unwrap();
    let manifest = root.join("Cargo.toml");
    let workspace = fs::read_to_string(&manifest).unwrap();
    fs::write(
        manifest,
        format!(
            "{workspace}\n[package]\nname = \"base\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"
        ),
    )
    .unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(root.join("codec/Cargo.toml"))
        .unwrap()
        .write_all(b"\n[dependencies]\nbase = { path = \"..\" }\n")
        .unwrap();
    ok(s.cmd("cargo").current_dir(&root).arg("generate-lockfile"));
    ok(s.cmd("git").current_dir(&root).args(["add", "."]));
    commit(&s, &root);
    fs::write(root.join("src/lib.rs"), "pub fn edit() {}").unwrap();
    let out = ok(s.rba(&["plan", "--json"]).current_dir(&root));
    let plan: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        plan["command"],
        json!([
            "cargo", "test", "-p", "base", "-p", "cli", "-p", "codec", "-p", "service"
        ])
    );
}

#[test]
fn branch_untracked_and_unknown_inputs() {
    let s = Sandbox::new();
    let root = s.workspace("project");
    let plan = |extra: &[&str]| {
        let out = ok(s.rba(&["plan", "--json"]).args(extra).current_dir(&root));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["command"].clone()
    };
    let full = json!(["cargo", "test", "--workspace"]);
    let cli = json!(["cargo", "test", "-p", "cli"]);
    let preview = ok(s.rba(&["plan", "--json"]).current_dir(&root));
    let workspace: Value = serde_json::from_slice(&preview.stdout).unwrap();
    assert_eq!(workspace["scope"], "workspace");
    assert_eq!(workspace.get("selected_packages"), Some(&Value::Null));
    assert_eq!(workspace["command"], full);
    assert_eq!(plan(&[]), full);
    fs::write(root.join("cli/src/new.rs"), "").unwrap();
    assert_eq!(plan(&[]), cli);
    ok(s.cmd("git").current_dir(&root).args(["add", "."]));
    assert_eq!(plan(&[]), cli);
    commit(&s, &root);
    assert_eq!(plan(&[]), full);
    assert_eq!(plan(&["--base", "HEAD~1"]), cli);
    fs::write(root.join("cli/build.rs"), "fn main() {}").unwrap();
    assert_eq!(plan(&["--base", "HEAD~1"]), full);
    fs::remove_file(root.join("cli/build.rs")).unwrap();
    fs::remove_file(root.join("cli/src/new.rs")).unwrap();
    assert_eq!(plan(&[]), cli);
    fs::remove_file(root.join("Cargo.lock")).unwrap();
    assert_eq!(plan(&[]), full);
    assert!(!root.join("Cargo.lock").exists());
}

#[test]
fn original_scope_and_explicit_paths_are_preserved() {
    let s = Sandbox::new();
    let root = s.workspace("project");
    let out = ok(s
        .rba(&[
            "cargo",
            "test",
            "--workspace",
            "--",
            "--exact",
            "other_case",
        ])
        .current_dir(&root)
        .env("CARGO_TARGET_DIR", s.0.join("custom")));
    assert!(text(&out.stdout).contains("other_case ... ok"));
    assert!(!text(&out.stdout).contains("cli_case ... ok"));
    assert!(s.0.join("custom").is_dir());
    assert!(!s.0.join("cache").exists());
    let out = ok(s.rba(&["cargo", "test", "--workspace"]).current_dir(&root));
    assert!(text(&out.stdout).contains("other_case ... ok"));
    assert!(text(&out.stdout).contains("cli_case ... ok"));
    assert!(s.slot(&root).join("build").is_dir());
}

#[test]
fn replacing_one_workspace_member_invalidates_the_old_generation() {
    let s = Sandbox::new();
    let root = s.workspace("workspace");
    let mut test = s.rba(&["cargo", "test", "-p", "cli", "--lib"]);
    test.current_dir(&root);
    ok(&mut test);
    let previous = s.slot(&root);
    let codec = root.join("codec");
    let moved = s.0.join("moved");
    fs::rename(&codec, &moved).unwrap();
    fs::create_dir_all(codec.join("src")).unwrap();
    fs::copy(moved.join("Cargo.toml"), codec.join("Cargo.toml")).unwrap();
    fs::write(codec.join("src/lib.rs"), "pub fn value() -> u8 { 2 }").unwrap();
    age(&codec.join("src/lib.rs"), 2);
    let out = test.output().unwrap();
    assert_eq!(out.status.code(), Some(101));
    assert!(text(&out.stdout).contains("cli_case ... FAILED"));
    let generations = s.slots(&root);
    assert_eq!(generations.len(), 2);
    age(&previous.join("workspace"), 15);
    ok(&mut s.rba(&["gc", "--apply"]));
    assert!(!previous.join("build").exists());
    assert!(generations.iter().any(|slot| slot.join("build").exists()));
}

#[test]
fn gc_respects_preview_lock_age_and_unmanaged_data() {
    let s = Sandbox::new();
    let root = s.workspace("project");
    ok(s.rba(&["cargo", "check"]).current_dir(&root));
    let slot = s.slot(&root);
    let owner = slot.join("workspace");
    let build = slot.join("build");
    let unrelated = s.0.join("cache/v1/unmanaged/build");
    fs::create_dir_all(&unrelated).unwrap();
    let protected = root.join("target/keep");
    fs::write(&protected, "keep").unwrap();
    let mut gc = s.rba(&["gc", "--apply"]);
    ok(&mut gc);
    assert!(build.exists());
    age(&owner, 15);
    let preview = ok(&mut s.rba(&["gc"]));
    assert!(text(&preview.stdout).contains("would-remove"));
    assert!(build.exists());
    let lock = File::open(&owner).unwrap();
    lock.lock_shared().unwrap();
    assert!(text(&ok(&mut gc).stdout).contains("busy"));
    assert!(build.exists());
    drop(lock);
    ok(&mut gc);
    assert!(!build.exists());
    assert!(unrelated.exists() && protected.exists());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join("target"), build).unwrap();
        ok(&mut gc);
        assert!(protected.exists());
    }
}

#[test]
fn budget_trims_incremental_only_and_compiled_targets_stay_fresh() {
    let s = Sandbox::new();
    let root = s.workspace("project");
    let mut check = s.rba(&["cargo", "check", "--workspace", "--message-format=json"]);
    check.current_dir(&root);
    ok(&mut check);
    let slot = s.slot(&root);
    let owner = slot.join("workspace");
    let build = slot.join("build");
    let incremental = build.join("debug/incremental");
    fs::create_dir_all(&incremental).unwrap();
    File::create(incremental.join("sparse"))
        .unwrap()
        .set_len(64 << 20)
        .unwrap();
    let unrelated = build.join("debug/build/script/out/incremental");
    fs::create_dir_all(&unrelated).unwrap();
    fs::write(unrelated.join("keep"), "data").unwrap();
    let mut preview = s.rba(&["gc"]);
    preview.env("RBA_MAX_MIB", "32").env("RBA_MAX_GIB", "1");
    let mut apply = s.rba(&["gc", "--apply"]);
    apply.env("RBA_MAX_MIB", "32");
    assert!(text(&ok(&mut apply).stdout).contains("keep"));
    age(&owner, 2);
    let plan = text(&ok(&mut preview).stdout);
    assert!(plan.contains("would-trim") && plan.contains("budget: 33554432"));
    assert!(incremental.exists());
    let lock = File::open(&owner).unwrap();
    lock.lock_shared().unwrap();
    assert!(text(&ok(&mut apply).stdout).contains("busy"));
    assert!(incremental.exists());
    drop(lock);
    let result = text(&ok(&mut apply).stdout);
    assert!(result.contains("trimmed"));
    assert_eq!(plan.lines().last(), result.lines().last());
    assert!(!incremental.exists());
    assert!(unrelated.join("keep").is_file());
    let out = ok(&mut check);
    let fresh = text(&out.stdout)
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|msg| msg["reason"] == "compiler-artifact")
        .map(|msg| msg["fresh"].as_bool().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(fresh, vec![true; 4]);
    age(&owner, 15);
    assert!(text(&ok(&mut apply).stdout).contains("removed"));
    assert!(!build.exists());
}

#[test]
fn budget_considers_combined_savings_before_evicting_any_build() {
    let s = Sandbox::new();
    let mut slots = Vec::new();
    for (name, days) in [("old", 3), ("new", 2)] {
        let root = s.workspace(name);
        ok(s.rba(&["cargo", "check"]).current_dir(&root));
        let slot = s.slot(&root);
        let build = slot.join("build");
        let incremental = build.join("debug/incremental");
        fs::create_dir_all(&incremental).unwrap();
        File::create(build.join("compiled"))
            .unwrap()
            .set_len(24 << 20)
            .unwrap();
        File::create(incremental.join("sparse"))
            .unwrap()
            .set_len(32 << 20)
            .unwrap();
        age(&slot.join("workspace"), days);
        slots.push(slot);
    }
    let mut gc = s.rba(&["gc", "--apply"]);
    let report = text(&ok(gc.env("RBA_MAX_MIB", "64")).stdout);
    assert_eq!(report.matches("trimmed").count(), 2, "{report}");
    for slot in &slots {
        assert!(slot.join("build/compiled").exists());
        assert!(!slot.join("build/debug/incremental").exists());
    }
    // Once incremental data is exhausted, remove just the oldest build.
    let report = text(&ok(gc.env("RBA_MAX_MIB", "29")).stdout);
    assert_eq!(report.matches("removed").count(), 1, "{report}");
    assert!(!slots[0].join("build").exists());
    assert!(slots[1].join("build").exists());
}

#[test]
fn automatic_trim_preserves_recent_data_and_the_daily_limit() {
    let s = Sandbox::new();
    let cold = s.workspace("cold");
    let hot = s.workspace("hot");
    for project in [&cold, &hot] {
        ok(s.rba(&["cargo", "check"]).current_dir(project));
    }
    let cold = s.slot(&cold);
    let hot = s.slot(&hot);
    let marker = s.0.join("cache/v1/last-gc");
    let incremental = cold.join("build/debug/incremental");
    fs::create_dir_all(&incremental).unwrap();
    File::create(incremental.join("sparse"))
        .unwrap()
        .set_len(40 << 20)
        .unwrap();
    File::create(hot.join("build/compiled"))
        .unwrap()
        .set_len(40 << 20)
        .unwrap();
    age(&cold.join("workspace"), 2);
    age(&marker, 2);
    let mut auto = s.rba(&["gc", "--auto"]);
    let invalid = auto.env("RBA_MAX_MIB", "0").output().unwrap();
    assert!(!invalid.status.success());
    assert!(incremental.exists());
    ok(auto.env("RBA_MAX_MIB", "64"));
    assert!(!incremental.exists());
    assert!(hot.join("build/compiled").exists());
    ok(auto.env("RBA_MAX_MIB", "1"));
    assert!(cold.join("build").exists());
}

#[test]
fn periodic_gc_only_evicts_cold_workspaces_over_budget() {
    let s = Sandbox::new();
    let old = s.workspace("old");
    let new = s.workspace("new");
    ok(s.rba(&["cargo", "check"]).current_dir(&old));
    let slot = s.slot(&old);
    File::create(slot.join("build/sparse"))
        .unwrap()
        .set_len(1 << 30)
        .unwrap();
    age(&slot.join("workspace"), 2);
    let marker = s.0.join("cache/v1/last-gc");
    age(&marker, 2);
    let before = marker.metadata().unwrap().modified().unwrap();
    ok(s.rba(&["cargo", "check"])
        .current_dir(&new)
        .env("RBA_MAX_GIB", "1"));
    // The maintenance process does not hold open Cargo's stdout/stderr.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while marker.metadata().unwrap().modified().unwrap() == before
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(marker.metadata().unwrap().modified().unwrap() > before);
    assert!(!slot.join("build").exists());
    assert!(fs::read_dir(slot).unwrap().all(|e| {
        !e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".collect-")
    }));
    assert!(s.slot(&new).join("build").exists());
}

#[test]
fn unsuccessful_gc_does_not_postpone_the_next_attempt() {
    let s = Sandbox::new();
    let base = s.0.join("cache/v1");
    fs::create_dir_all(&base).unwrap();
    let marker = base.join("last-gc");
    fs::write(&marker, "").unwrap();
    age(&marker, 2);
    let stamp = || marker.metadata().unwrap().modified().unwrap();
    let before = stamp();
    let invalid = s
        .rba(&["gc", "--auto"])
        .env("RBA_MAX_GIB", "0")
        .output()
        .unwrap();
    assert!(!invalid.status.success());
    assert_eq!(stamp(), before);
    ok(&mut s.rba(&["gc", "--auto"]));
    let completed = stamp();
    assert!(completed > before);
    ok(&mut s.rba(&["gc", "--auto"]));
    assert_eq!(stamp(), completed);
}

#[test]
fn codex_install_round_trips_existing_rtk_config() {
    let s = Sandbox::new();
    fs::create_dir(s.0.join("codex")).unwrap();
    let file = s.0.join("codex/hooks.json");
    let original = json!({"hooks": {"PreToolUse": [{"matcher":"Bash","hooks":[
        {"type":"command","command":"rtk hook codex","timeout":5},
        {"type":"command","command":"other"}
    ]}]}});
    fs::write(&file, original.to_string()).unwrap();
    let mut init = s.rba(&["init", "-g", "--codex"]);
    ok(&mut s.rba(&["init", "-g", "--codex", "--dry-run"]));
    let read = || serde_json::from_slice::<Value>(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(read(), original);
    ok(&mut init);
    let first = read();
    assert_eq!(
        first["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
        "rba hook codex --rtk"
    );
    ok(&mut init);
    assert_eq!(read(), first);
    ok(init.arg("--uninstall"));
    assert_eq!(read(), original);
}

#[test]
fn codex_repairs_only_standard_rtk_duplicates_and_uninstalls_once() {
    let s = Sandbox::new();
    let home = s.0.join("codex");
    fs::create_dir(&home).unwrap();
    let path = home.join("hooks.json");
    let group = |cmd: &str| json!({"matcher":"Bash","hooks":[{"type":"command","command":cmd}]});
    let rtk = group("rtk hook codex");
    let chain = group("rba hook codex --rtk");
    let other = group("unrelated");
    let read = || serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
    for existing in [chain.clone(), group("rba hook codex")] {
        let before = json!({"hooks":{"PreToolUse":[other,existing,rtk]}});
        fs::write(&path, before.to_string()).unwrap();
        ok(&mut s.rba(&["init", "-g", "--codex", "--dry-run"]));
        assert_eq!(read(), before);
        for _ in 0..2 {
            ok(&mut s.rba(&["init", "-g", "--codex"]));
            assert_eq!(read()["hooks"]["PreToolUse"], json!([other, chain]));
        }
        ok(&mut s.rba(&["init", "-g", "--codex", "--uninstall"]));
        assert_eq!(read(), json!({"hooks":{"PreToolUse":[other,rtk]}}));
    }
    let mut custom = rtk.clone();
    custom["hooks"][0]["timeout"] = json!(20);
    let original = json!({"hooks":{"PreToolUse":[chain,custom]}});
    fs::write(&path, original.to_string()).unwrap();
    assert!(
        !s.rba(&["init", "-g", "--codex"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(read(), original);
    assert!(
        !s.rba(&["init", "-g", "--codex", "--uninstall"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(read(), original);
    let empty = json!({"hooks":{"PreToolUse":[{"matcher":"Other","hooks":[]}]}});
    fs::write(&path, empty.to_string()).unwrap();
    ok(&mut s.rba(&["init", "-g", "--codex"]));
    ok(&mut s.rba(&["init", "-g", "--codex", "--uninstall"]));
    assert_eq!(read(), empty);
}

#[test]
fn session_guidance_is_short_and_only_for_rust_projects() {
    let s = Sandbox::new();
    let root = s.workspace("project");
    let session = |cwd: &Path| {
        let mut child = s
            .rba(&["hook", "session"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        serde_json::to_writer(
            child.stdin.take().unwrap(),
            &json!({"hook_event_name":"SessionStart","cwd":cwd}),
        )
        .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    assert!(session(&s.0).is_empty());
    let hint = session(&root.join("codec/src"));
    for word in [
        "rba plan --json",
        "rba test --affected",
        "CI",
        "cargo clean",
        "rba reuse --json",
        "rba storage --json",
        "Disk ",
    ] {
        assert!(hint.contains(word));
    }
    assert!(!hint.contains("consumers"));
    assert!(!s.0.join("cache").exists());
    #[cfg(unix)]
    {
        ok(s.rba(&["share", "--root"]).arg(&s.0));
        let shared = session(&root);
        assert!(shared.contains("rba consumers --json"));
        assert!(shared.contains("incomplete"));
        assert!(shared.contains("rba reuse --observed --json"));
        assert!(shared.len() < 320);
    }
}

#[test]
fn codex_hook_wraps_only_simple_commands() {
    let s = Sandbox::new();
    for (cmd, expected) in [
        ("cargo test --workspace", Some("rba cargo test --workspace")),
        (
            "cargo test -p thing -- --exact foo",
            Some("rba cargo test -p thing -- --exact foo"),
        ),
        ("cargo clean", None),
        ("cargo test && echo ok", None),
        ("cargo test --target-dir custom", None),
        ("rba cargo check", None),
    ] {
        let input =
            json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":cmd}});
        let mut child = s
            .rba(&["hook", "codex"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        if let Some(expected) = expected {
            let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(
                reply["hookSpecificOutput"]["updatedInput"]["command"],
                expected
            );
        } else {
            assert!(out.stdout.is_empty());
        }
    }
}

#[test]
fn integration_targets_use_the_package_graph_unless_explicitly_scoped() {
    let s = Sandbox::new();
    let root = s.workspace("project");
    fs::create_dir_all(root.join("codec/tests/common")).unwrap();
    fs::write(
        root.join("codec/tests/parsing.rs"),
        "#[test] fn handles_input() {}",
    )
    .unwrap();
    let mut run = s.rba(&["test", "--affected"]);
    run.current_dir(&root);
    let out = ok(&mut run);
    assert!(text(&out.stdout).contains("cargo test -p cli -p codec -p service"));
    assert!(text(&out.stdout).contains("codec_case"));
    let out = ok(s
        .rba(&["cargo", "test", "-p", "codec", "--test", "parsing"])
        .current_dir(&root));
    assert!(text(&out.stdout).contains("handles_input ... ok"));
    assert!(!text(&out.stdout).contains("codec_case"));
    fs::write(root.join("codec/tests/common/mod.rs"), "").unwrap();
    let out = ok(s.rba(&["plan"]).current_dir(&root));
    assert!(text(&out.stdout).contains("cargo test -p cli -p codec -p service"));
}

#[test]
fn integration_entry_used_as_a_module_cannot_hide_a_failing_consumer() {
    let s = Sandbox::new();
    let root = s.workspace("project");
    let tests = root.join("codec/tests");
    fs::create_dir(&tests).unwrap();
    let common = tests.join("common.rs");
    fs::write(&common, "pub fn value() -> u8 { 1 }").unwrap();
    fs::write(
        tests.join("client.rs"),
        "mod common; #[test] fn consumer() {assert_eq!(common::value(), 1)}",
    )
    .unwrap();
    ok(s.cmd("git").current_dir(&root).args(["add", "."]));
    commit(&s, &root);
    for extra in ["", "#[test] fn smoke() {assert!(value() > 0)}"] {
        fs::write(&common, format!("pub fn value() -> u8 {{ 2 }} {extra}")).unwrap();
        let out = s
            .rba(&["test", "--affected"])
            .current_dir(&root)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(101), "{}", text(&out.stderr));
        assert!(text(&out.stdout).contains("test consumer ... FAILED"));
    }
}

#[test]
fn status_reports_dependencies_but_does_not_collect_them() {
    let s = Sandbox::new();
    let root = s.workspace("project");
    let registry = s.0.join("cargo-home/registry");
    fs::create_dir(&registry).unwrap();
    fs::write(registry.join("keep"), "cache").unwrap();
    let out = ok(s.rba(&["status"]).current_dir(&root));
    assert!(text(&out.stdout).contains("unmanaged"));
    assert!(text(&out.stdout).contains("registry"));
    ok(s.rba(&["gc", "--apply"]).current_dir(&root));
    assert!(registry.join("keep").is_file());
}

#[cfg(unix)]
#[test]
fn chained_hook_preserves_rtk_decisions() {
    use std::os::unix::fs::PermissionsExt;
    let s = Sandbox::new();
    let mock = s.0.join("rtk");
    fs::write(
        &mock,
        "#!/bin/sh\n/bin/cat >/dev/null\nprintf '%s' \"$REPLY_JSON\"\n",
    )
    .unwrap();
    fs::set_permissions(mock, fs::Permissions::from_mode(0o700)).unwrap();
    let input = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"cargo test"}});
    for decision in ["allow", "deny"] {
        let rtk = json!({"hookSpecificOutput":{"permissionDecision":decision,"updatedInput":{"command":"rtk cargo test"}}});
        let mut child = s
            .rba(&["hook", "codex", "--rtk"])
            .env("PATH", &s.0)
            .env("REPLY_JSON", rtk.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
        if decision == "allow" {
            assert_eq!(
                reply["hookSpecificOutput"]["updatedInput"]["command"],
                "rba rtk cargo test"
            );
        } else {
            assert_eq!(reply, rtk);
        }
    }
}

#[cfg(unix)]
fn traced_cargo(s: &Sandbox, dir: &Path, args: &[&str]) -> Command {
    use std::os::unix::fs::PermissionsExt;
    let path = s.0.join("cargo");
    if !path.exists() {
        fs::write(
            &path,
            r#"#!/bin/sh
if [ "$1" = metadata ]; then
    echo metadata >> "$LOG"
else
    printf '%s,%s\n' "$CARGO_BUILD_JOBS" "$RUST_TEST_THREADS" >> "$LOG"
fi
PATH="$REAL_PATH" exec cargo "$@"
"#,
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut cmd = s.rba(args);
    cmd.current_dir(dir)
        .env("LOG", s.0.join("trace"))
        .env("REAL_PATH", std::env::var_os("PATH").unwrap())
        .env("PATH", &s.0);
    cmd
}

#[cfg(unix)]
#[test]
fn warm_build_skips_metadata_and_writes_until_inputs_change() {
    let s = Sandbox::new();
    let root = s.workspace("project");
    let mut check = traced_cargo(&s, &root, &["cargo", "check", "-q"]);
    let out = ok(&mut check);
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
    let owner = s.slot(&root).join("workspace");
    let before = owner.metadata().unwrap().modified().unwrap();
    let log = || {
        fs::read_to_string(s.0.join("trace"))
            .unwrap()
            .matches("metadata")
            .count()
    };
    fs::write(root.join("codec/src/helper.rs"), "").unwrap();
    ok(&mut check);
    assert_eq!(log(), 1);
    assert_eq!(owner.metadata().unwrap().modified().unwrap(), before);
    fs::OpenOptions::new()
        .append(true)
        .open(root.join("Cargo.toml"))
        .unwrap()
        .write_all(b"\n# changed\n")
        .unwrap();
    ok(&mut check);
    assert_eq!(log(), 2);
    fs::create_dir(root.join(".cargo")).unwrap();
    fs::write(
        root.join(".cargo/config.toml"),
        "[build]\ntarget-dir = \"alt\"\n",
    )
    .unwrap();
    ok(&mut check);
    assert!(root.join("alt/debug").exists());
    assert_eq!(log(), 3);
}

#[cfg(unix)]
#[test]
fn affected_only_queries_cargo_once_and_limits_default_jobs() {
    let s = Sandbox::new();
    let root = s.workspace("project");
    fs::write(root.join("cli/src/new.rs"), "").unwrap();
    ok(&mut traced_cargo(&s, &root, &["test", "--affected"]));
    let defaults = std::thread::available_parallelism().unwrap().get().min(2);
    let log = s.0.join("trace");
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        format!("metadata\n{defaults},{defaults}\n")
    );
    ok(traced_cargo(&s, &root, &["cargo", "test", "-p", "cli"])
        .env("CARGO_BUILD_JOBS", "3")
        .env("RUST_TEST_THREADS", "4"));
    ok(&mut traced_cargo(
        &s,
        &root,
        &["cargo", "test", "-p", "cli", "-j1"],
    ));
    ok(traced_cargo(&s, &root, &["cargo", "test", "-p", "cli"]).env("RBA_JOBS", "0"));
    assert!(fs::read_to_string(&log).unwrap().ends_with("3,4\n,\n,\n"));
}

#[test]
fn cache_failure_is_silent_and_cargo_output_is_preserved() {
    let s = Sandbox::new();
    let root = s.workspace("project");
    let args = ["cargo", "check", "--quiet", "--message-format=json"];
    let mut check = s.rba(&args);
    check
        .current_dir(&root)
        .env("RBA_HOME", "invalid-relative-path");
    let out = ok(&mut check);
    assert!(out.stderr.is_empty());
    assert!(
        text(&out.stdout)
            .lines()
            .all(|line| serde_json::from_str::<Value>(line).is_ok())
    );
    assert!(text(&out.stdout).contains("build-finished"));
    assert!(text(&ok(check.env("RBA_TRACE", "1")).stderr).contains("original Cargo paths"));
    assert!(!s.0.join("cache").exists());
}

#[test]
fn automatic_gc_can_be_disabled_and_coalesces_daily_runs() {
    let s = Sandbox::new();
    let root = s.workspace("project");
    let mut check = s.rba(&["cargo", "check", "-q"]);
    check.current_dir(&root);
    ok(&mut check);
    let stamp = s.0.join("cache/v1/last-gc");
    age(&stamp, 2);
    let before = stamp.metadata().unwrap().modified().unwrap();
    ok(check.env("RBA_AUTO_GC", "0"));
    ok(s.rba(&["gc", "--auto"]).env("RBA_AUTO_GC", "0"));
    assert_eq!(stamp.metadata().unwrap().modified().unwrap(), before);
    let mut auto = s.rba(&["gc", "--auto"]);
    let lock = File::options().write(true).open(&stamp).unwrap();
    lock.lock().unwrap();
    ok(&mut auto);
    assert_eq!(stamp.metadata().unwrap().modified().unwrap(), before);
    drop(lock);
    let out = ok(&mut auto);
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
    let after = stamp.metadata().unwrap().modified().unwrap();
    assert!(after > before);
    ok(&mut auto);
    assert_eq!(stamp.metadata().unwrap().modified().unwrap(), after);
}

#[test]
fn existing_native_target_is_reused_but_never_collected() {
    let s = Sandbox::new();
    let root = s.workspace("existing");
    ok(s.cmd("cargo")
        .current_dir(&root)
        .args(["check", "--workspace"]));
    let mut check = s.rba(&["cargo", "check", "--workspace", "--message-format=json"]);
    check.current_dir(root.join("cli"));
    let out = ok(&mut check);
    let freshness = text(&out.stdout)
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|item| item["reason"] == "compiler-artifact")
        .map(|item| item["fresh"].as_bool().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(freshness, vec![true; 4]);
    let slot = s.slot(&root);
    assert!(!slot.join("build").exists());
    age(&slot.join("workspace"), 20);
    ok(&mut s.rba(&["gc", "--apply"]));
    assert!(root.join("target/debug").is_dir());
    assert!(text(&ok(&mut check).stdout).contains("\"fresh\":true"));
    // After an explicit native clean, the next build may use an RBA slot.
    ok(s.cmd("cargo").current_dir(&root).arg("clean"));
    ok(&mut check);
    assert!(slot.join("build").is_dir());
}

#[test]
fn metadata_alone_does_not_opt_out_of_automatic_gc() {
    let s = Sandbox::new();
    let root = s.workspace("clean");
    fs::write(root.join("cli/src/new.rs"), "").unwrap();
    ok(s.rba(&["test", "--affected"]).current_dir(&root));
    assert!(s.slot(&root).join("build").is_dir());
}

#[test]
fn invalid_base_never_starts_workspace_tests() {
    let s = Sandbox::new();
    let root = s.workspace("bad-base");
    for args in [
        &["test", "--affected", "--base", "--json"][..],
        &["plan", "--base", "--json"],
        &["plan", "--base", ""],
        &["plan", "--json", "--json"],
    ] {
        let out = s.rba(args).current_dir(&root).output().unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
    }
    assert!(!root.join("target").exists());
    assert!(!s.0.join("cache").exists());
}

#[test]
fn cross_package_target_is_never_reduced_to_its_file_owner() {
    let s = Sandbox::new();
    let root = s.workspace("external");
    File::options()
        .append(true)
        .open(root.join("other/Cargo.toml"))
        .unwrap()
        .write_all(b"\n[[test]]\nname='external'\npath='../cli/src/external.rs'\n")
        .unwrap();
    let file = root.join("cli/src/external.rs");
    fs::write(&file, "#[test] fn external_case() {}").unwrap();
    ok(s.cmd("git").current_dir(&root).args(["add", "."]));
    commit(&s, &root);
    fs::write(&file, "#[test] fn external_case() { panic!() }").unwrap();
    assert_fallback_failure(&s, &root, "external_case", "target path");
}

fn assert_fallback_failure(s: &Sandbox, root: &Path, case: &str, reason: &str) {
    let plan = ok(s.rba(&["plan", "--json"]).current_dir(root));
    let plan: Value = serde_json::from_slice(&plan.stdout).unwrap();
    assert_eq!(plan["scope"], "workspace", "{plan}");
    assert!(plan["reason"].as_str().unwrap().contains(reason), "{plan}");
    for _ in 0..2 {
        let out = s
            .rba(&["test", "--affected"])
            .current_dir(root)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(101), "{}", text(&out.stderr));
        assert!(text(&out.stdout).contains(&format!("{case} ... FAILED")));
    }
}

#[test]
fn shared_feature_unification_preserves_the_workspace_failure() {
    let s = Sandbox::new();
    let root = s.workspace("features");
    File::options()
        .append(true)
        .open(root.join("codec/Cargo.toml"))
        .unwrap()
        .write_all(b"\n[features]\nx=[]\n")
        .unwrap();
    File::options()
        .append(true)
        .open(root.join("other/Cargo.toml"))
        .unwrap()
        .write_all(b"\n[dependencies]\ncodec={path='../codec', features=['x']}\n")
        .unwrap();
    fs::write(
        root.join("codec/src/lib.rs"),
        r#"pub fn value()->u8 {1}
        pub fn enabled()->bool { cfg!(feature="x") }"#,
    )
    .unwrap();
    ok(s.cmd("cargo").current_dir(&root).arg("generate-lockfile"));
    ok(s.cmd("git").current_dir(&root).args(["add", "."]));
    commit(&s, &root);
    File::options()
        .append(true)
        .open(root.join("service/src/lib.rs"))
        .unwrap()
        .write_all(b"\n#[test] fn feature_case() { assert!(!codec::enabled()); }")
        .unwrap();
    ok(s.rba(&["cargo", "test", "-p", "service"])
        .current_dir(&root));
    assert_fallback_failure(&s, &root, "feature_case", "features");
}
