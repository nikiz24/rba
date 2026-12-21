use super::*;

fn project(s: &Sandbox, name: &str) -> PathBuf {
    let dir = s.0.join("trusted").join(name);
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname='probe'\nversion='0.1.0'\nedition='2021'\n",
    )
    .unwrap();
    let source = dir.join("src/lib.rs");
    fs::write(&source, format!("#[test] fn from_{name}() {{}}")).unwrap();
    age(&source, 2);
    dir
}

fn enable(s: &Sandbox) {
    ok(&mut s.rba(&["share", "--root", "trusted"]));
}

fn shared_slot(s: &Sandbox) -> PathBuf {
    let root = s.0.join("trusted").canonicalize().unwrap();
    fs::read_dir(s.0.join("cache/v1"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|dir| {
            fs::read_to_string(dir.join("workspace")).ok()
                == Some(format!("shared:{}", root.display()))
        })
        .unwrap()
}

#[test]
fn identical_package_names_do_not_run_each_others_tests() {
    let s = Sandbox::new();
    let a = project(&s, "first");
    let b = project(&s, "second");
    enable(&s);
    for (dir, name, warm) in [
        (&a, "first", false),
        (&b, "second", false),
        (&a, "first", true),
        (&b, "second", true),
    ] {
        let result = ok(s
            .rba(&["cargo", "test", "--lib", "--message-format=json"])
            .current_dir(dir));
        let stdout = text(&result.stdout);
        assert!(
            stdout.contains(&format!("test from_{name} ... ok")),
            "{stdout}"
        );
        assert!(stdout.contains(&format!("\"fresh\":{warm}")), "{stdout}");
        let slot = s.slot(dir);
        assert!(!slot.join("build").exists());
        // Keep shared builds usable with env implementations that enforce argv[0].
        assert_eq!(
            fs::read_link(slot.join("env")).unwrap(),
            Path::new("/usr/bin/env")
        );
        assert!(shared_slot(&s).join("build").exists());
    }
    // A new failure in just one workspace must not be hidden by the pool.
    fs::write(b.join("src/lib.rs"), "#[test] fn broken() {panic!()}").unwrap();
    let failed = s
        .rba(&["test", "--affected"])
        .current_dir(&b)
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(101));
    assert!(text(&failed.stdout).contains("test broken ... FAILED"));
    assert!(
        text(&ok(s.rba(&["test", "--affected"]).current_dir(&a)).stdout).contains("from_first")
    );
}

#[test]
fn introducing_a_path_outside_the_trusted_root_forces_isolation() {
    let s = Sandbox::new();
    let root = project(&s, "first");
    enable(&s);
    let mut check = s.rba(&["cargo", "check"]);
    check.current_dir(&root);
    ok(&mut check);
    let slot = s.slot(&root);
    assert!(!slot.join("build").exists());
    let dep = project(&s, "helper");
    fs::write(
        dep.join("Cargo.toml"),
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2021'\n",
    )
    .unwrap();
    fs::rename(&dep, s.0.join("helper")).unwrap();
    File::options()
        .append(true)
        .open(root.join("Cargo.toml"))
        .unwrap()
        .write_all(b"[dependencies]\nhelper={path='../../helper'}\n")
        .unwrap();
    ok(&mut check);
    assert!(!slot.join("build").exists());
    let slots = s.slots(&root);
    assert_eq!(slots.len(), 2);
    assert!(slots.iter().any(|slot| slot.join("build").is_dir()));
    assert!(shared_slot(&s).join("build").exists());
}

#[test]
fn opt_in_preserves_existing_layouts_and_respects_boundaries() {
    let s = Sandbox::new();
    let old = project(&s, "old");
    let native = project(&s, "native");
    let check = |dir: &Path| {
        ok(s.rba(&["cargo", "check"]).current_dir(dir));
    };
    assert!(text(&ok(&mut s.rba(&["share"])).stdout).contains("off"));
    check(&old);
    ok(s.cmd("cargo").current_dir(&native).arg("check"));
    enable(&s);
    check(&old);
    check(&native);
    assert!(s.slot(&old).join("build").exists());
    assert!(!s.slot(&native).join("build").exists());
    let outside = s.0.join("trusted-other");
    fs::rename(project(&s, "outside"), &outside).unwrap();
    check(&outside);
    assert!(s.slot(&outside).join("build").exists());
    let wrapped = project(&s, "wrapped");
    ok(s.rba(&["cargo", "check"])
        .current_dir(&wrapped)
        .env("RUSTC_WORKSPACE_WRAPPER", "/usr/bin/env"));
    // The wrapper must never use the shared pool or permanently create
    // the private/build marker which would disable later ordinary sharing.
    let diagnosis: Value = serde_json::from_slice(
        &ok(s
            .rba(&["doctor", "--json"])
            .current_dir(&wrapped)
            .env("RUSTC_WORKSPACE_WRAPPER", "/usr/bin/env"))
        .stdout,
    )
    .unwrap();
    assert_eq!(diagnosis["route"], "private");
    assert!(Path::new(diagnosis["build_dir"].as_str().unwrap()).is_dir());
    assert!(!s.slot(&wrapped).join("build").exists());
    let configured = project(&s, "configured");
    fs::create_dir(configured.join(".cargo")).unwrap();
    fs::write(configured.join(".cargo/config.toml"), "[build]\njobs=1\n").unwrap();
    check(&configured);
    assert!(s.slot(&configured).join("build").exists());
    let shared = project(&s, "shared");
    check(&shared);
    assert!(!s.slot(&shared).join("build").exists());
    ok(&mut s.rba(&["share", "--off"]));
    check(&shared);
    assert!(s.slot(&shared).join("build").exists());
    assert!(shared_slot(&s).join("build").exists());
}

#[test]
fn pool_ages_and_locks_as_one_cache() {
    let s = Sandbox::new();
    let first = project(&s, "first");
    let second = project(&s, "second");
    enable(&s);
    ok(s.rba(&["cargo", "check"]).current_dir(&first));
    let pool = shared_slot(&s);
    let owner = pool.join("workspace");
    age(&owner, 20);
    ok(s.rba(&["cargo", "check"]).current_dir(&second));
    let mut gc = s.rba(&["gc", "--apply"]);
    let out = text(&ok(&mut gc).stdout);
    assert_eq!(out.matches("shared:").count(), 1);
    assert!(out.contains("keep"));
    age(&owner, 20);
    let lock = File::open(&owner).unwrap();
    lock.lock_shared().unwrap();
    assert!(text(&ok(&mut gc).stdout).contains("busy"));
    assert!(pool.join("build").exists());
    drop(lock);
    ok(&mut gc);
    assert!(!pool.join("build").exists());
    ok(s.rba(&["cargo", "check"]).current_dir(&first));
    assert!(pool.join("build").exists());
}

fn crate_at(s: &Sandbox, dir: &str, name: &str, deps: &str, code: &str) -> PathBuf {
    let path = project(s, dir);
    fs::write(
        path.join("Cargo.toml"),
        format!(
            "[package]\nname='{name}'\nversion='0.1.0'\nedition='2021'\n[dependencies]\n{deps}\n"
        ),
    )
    .unwrap();
    fs::write(path.join("src/lib.rs"), code).unwrap();
    age(&path.join("src/lib.rs"), 2);
    path
}

fn fresh(out: &Output, package: &str) -> bool {
    text(&out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|m| m["reason"] == "compiler-artifact" && m["target"]["name"] == package)
        .unwrap()["fresh"]
        .as_bool()
        .unwrap()
}

#[test]
fn common_path_dependencies_are_reused_and_consumers_see_changes() {
    let s = Sandbox::new();
    let leaf = crate_at(&s, "leaf", "leaf", "", "pub fn value()->i32{1}");
    crate_at(
        &s,
        "core",
        "common",
        "leaf={path='../leaf'}",
        "pub fn value()->i32{leaf::value()}",
    );
    crate_at(&s, "extra", "extra", "", "pub fn extra(){}");
    let a = crate_at(
        &s,
        "a",
        "client",
        "common={path='../core'}",
        "#[test] fn test_a(){assert_eq!(common::value(),1);}",
    );
    let b = crate_at(
        &s,
        "b",
        "client",
        "common={path='../core'}\nextra={path='../extra'}",
        "#[test] fn test_b(){extra::extra();assert_eq!(common::value(),1);}",
    );
    enable(&s);
    let test = |dir: &Path| {
        s.rba(&["cargo", "test", "--lib", "--message-format=json"])
            .current_dir(dir)
            .output()
            .unwrap()
    };
    let first = test(&a);
    assert!(first.status.success() && !fresh(&first, "common"));
    let second = test(&b);
    assert!(second.status.success() && text(&second.stdout).contains("test_b ... ok"));
    assert!(fresh(&second, "leaf") && fresh(&second, "common"));
    assert!(!fresh(&second, "client") && !fresh(&second, "extra"));
    fs::write(leaf.join("src/lib.rs"), "pub fn value()->i32{22}").unwrap();
    for (dir, expected, shared) in [(&a, "test_a", false), (&b, "test_b", true)] {
        let out = test(dir);
        assert_eq!(out.status.code(), Some(101));
        assert!(text(&out.stdout).contains(&format!("{expected} ... FAILED")));
        assert_eq!(fresh(&out, "leaf"), shared);
        assert_eq!(fresh(&out, "common"), shared);
        assert!(!fresh(&out, "client"));
    }
}

#[test]
fn changing_a_transitive_dependency_to_another_same_name_source_is_isolated() {
    let s = Sandbox::new();
    crate_at(&s, "left", "leaf", "", "pub fn value()->i32{1}");
    crate_at(&s, "right", "leaf", "", "pub fn value()->i32{2}");
    let common = crate_at(
        &s,
        "core",
        "common",
        "leaf={path='../left'}",
        "pub fn value()->i32{leaf::value()}",
    );
    let a = crate_at(
        &s,
        "app",
        "client",
        "common={path='../core'}",
        "#[test] fn check_value(){assert_eq!(common::value(),1);}",
    );
    enable(&s);
    let mut cmd = s.rba(&["cargo", "test", "--lib"]);
    cmd.current_dir(&a);
    ok(&mut cmd);
    assert!(!s.slot(&a).join("build").exists());
    let manifest = common.join("Cargo.toml");
    fs::write(
        &manifest,
        fs::read_to_string(&manifest)
            .unwrap()
            .replace("../left", "../right"),
    )
    .unwrap();
    let out = cmd.output().unwrap();
    assert_eq!(out.status.code(), Some(101));
    assert!(text(&out.stdout).contains("check_value ... FAILED"));
    let slots = s.slots(&a);
    assert_eq!(slots.len(), 2);
    assert!(slots.iter().any(|slot| slot.join("build").is_dir()));
}

#[test]
fn consumers_is_read_only_and_distinguishes_stale_manifests() {
    let s = Sandbox::new();
    let leaf = crate_at(&s, "leaf", "leaf", "", "pub fn value() {}");
    let mid = crate_at(
        &s,
        "mid",
        "mid",
        "leaf={path='../leaf'}",
        "pub fn value() {}",
    );
    let app = crate_at(&s, "app", "app", "mid={path='../mid'}", "pub fn value() {}");
    let other = project(&s, "other");
    enable(&s);
    for project in [&app, &mid, &other] {
        ok(s.rba(&["cargo", "check"]).current_dir(project));
    }
    let owner = shared_slot(&s).join("workspace");
    age(&owner, 2);
    let before = owner.metadata().unwrap().modified().unwrap();
    let report = || {
        let out = ok(s.rba(&["consumers", "--json"]).current_dir(&leaf));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let first = report();
    assert_eq!(
        first["consumers"],
        json!([app.canonicalize().unwrap(), mid.canonicalize().unwrap()])
    );
    assert_eq!(first["unverified"], json!([]));
    fs::write(
        app.join("Cargo.toml"),
        "[package]\nname='app'\nversion='0.1.0'\nedition='2021'\n",
    )
    .unwrap();
    let next = report();
    assert_eq!(next["consumers"], json!([mid.canonicalize().unwrap()]));
    assert_eq!(next["unverified"], json!([app.canonicalize().unwrap()]));
    assert_eq!(owner.metadata().unwrap().modified().unwrap(), before);
    ok(s.rba(&["cargo", "check"]).current_dir(app));
    assert_eq!(report()["unverified"], json!([]));
}

#[test]
fn simultaneous_first_builds_reserve_the_same_source() {
    let s = Sandbox::new();
    crate_at(&s, "core", "common", "", "pub fn value()->i32{1}");
    let start = |name: &str| {
        let dir = crate_at(
            &s,
            name,
            "client",
            "common={path='../core'}",
            &format!("#[test] fn from_{name}(){{assert_eq!(common::value(),1)}}"),
        );
        let child = s
            .rba(&["cargo", "test", "--lib"])
            .current_dir(&dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        (name.to_owned(), dir, child)
    };
    fs::create_dir_all(s.0.join("trusted")).unwrap();
    enable(&s);
    let builds = [start("first"), start("second")];
    for (name, dir, child) in builds {
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{}", text(&out.stderr));
        assert!(text(&out.stdout).contains(&format!("from_{name} ... ok")));
        assert!(!s.slot(&dir).join("build").exists());
    }
    assert!(shared_slot(&s).join("build").is_dir());
}

#[test]
fn replacing_a_project_at_the_same_path_never_runs_the_previous_binary() {
    for shared in [false, true] {
        let s = Sandbox::new();
        let root = project(&s, "first");
        if shared {
            enable(&s);
        }
        let mut test = s.rba(&["cargo", "test", "--lib", "--message-format=json"]);
        test.current_dir(&root);
        ok(&mut test);
        let old = s.slot(&root);
        let guard = File::open(old.join("workspace")).unwrap();
        guard.lock_shared().unwrap();
        fs::rename(&root, s.0.join("previous")).unwrap();
        crate_at(
            &s,
            "first",
            "probe",
            "",
            "#[test] fn replacement() {panic!()}",
        );
        age(&root.join("Cargo.toml"), 2);
        for attempt in 0..3 {
            if attempt == 2 {
                ok(s.rba(&["cargo", "clean", "--offline"]).current_dir(&root));
            }
            let out = test.output().unwrap();
            assert_eq!(out.status.code(), Some(101), "{}", text(&out.stderr));
            assert!(text(&out.stdout).contains("test replacement ... FAILED"));
            assert!(!text(&out.stdout).contains("from_first"));
            assert_eq!(fresh(&out, "probe"), attempt != 0);
        }
        assert!(old.join("workspace").is_file());
    }
}

#[test]
fn replacing_a_local_library_repeatedly_invalidates_its_consumers() {
    for shared in [true, false] {
        let s = Sandbox::new();
        let leaf = crate_at(&s, "base", "base", "", "pub fn value()->i32{1}");
        crate_at(
            &s,
            "library",
            "common",
            "base={path='../base'}",
            "pub fn value()->i32{base::value()}",
        );
        let app = crate_at(
            &s,
            "app",
            "client",
            "common={path='../library'}",
            "#[test] fn consumer(){assert_eq!(common::value(),1)}",
        );
        if shared {
            enable(&s);
        }
        let mut test = s.rba(&["cargo", "test", "--lib", "--message-format=json"]);
        test.current_dir(&app);
        ok(&mut test);
        assert!(fresh(&ok(&mut test), "base"));
        for value in [2, 1, 3] {
            fs::rename(&leaf, s.0.join(format!("old-{value}"))).unwrap();
            crate_at(
                &s,
                "base",
                "base",
                "",
                &format!("pub fn value()->i32{{{value}}}"),
            );
            let out = test.output().unwrap();
            assert_eq!(
                out.status.code(),
                Some(if value == 1 { 0 } else { 101 }),
                "shared={shared} value={value} {}",
                text(&out.stderr)
            );
            assert!(!fresh(&out, "base") && !fresh(&out, "client"));
            if shared {
                let out = ok(s.rba(&["consumers", "--json"]).current_dir(&leaf));
                let report: Value = serde_json::from_slice(&out.stdout).unwrap();
                assert_eq!(report["consumers"], json!([app.canonicalize().unwrap()]));
                assert_eq!(report["unverified"], json!([]));
            }
        }
    }
}

#[test]
fn nested_plain_cargo_clean_never_inherits_a_shared_build_path() {
    let s = Sandbox::new();
    let first = project(&s, "first");
    let second = project(&s, "second");
    fs::write(
        second.join("src/main.rs"),
        r#"
        fn main() {
            assert_eq!(std::env::args().nth(1).as_deref(), Some("--config"));
            let status = std::process::Command::new("cargo")
                .args(["clean", "--offline"]).status().unwrap();
            assert!(status.success());
            assert!(std::env::var_os("CARGO_BUILD_BUILD_DIR").is_none());
            assert!(std::env::var_os("RUSTC_WORKSPACE_WRAPPER").is_none());
        }
    "#,
    )
    .unwrap();
    let cache = s.0.join("with spaces and \"quotes\"");
    ok(s.rba(&["share", "--root", "trusted"])
        .env("RBA_HOME", &cache));
    let mut test = s.rba(&["cargo", "test", "--lib", "--message-format=json"]);
    test.current_dir(&first).env("RBA_HOME", &cache);
    ok(&mut test);
    ok(s.rba(&["cargo", "run", "--offline", "--", "--config"])
        .current_dir(&second)
        .env("RBA_HOME", &cache));
    assert!(fresh(&ok(&mut test), "probe"));
}

#[test]
fn cold_path_graph_is_queried_once_and_warm_checks_need_no_metadata() {
    let s = Sandbox::new();
    crate_at(&s, "base", "base", "", "pub fn value()->i32{1}");
    crate_at(
        &s,
        "library",
        "common",
        "base={path='../base'}",
        "pub fn value()->i32{base::value()}",
    );
    let app = crate_at(
        &s,
        "app",
        "client",
        "common={path='../library'}",
        "pub fn value()->i32{common::value()}",
    );
    enable(&s);
    let mut check = traced_cargo(&s, &app, &["cargo", "check", "--offline"]);
    for _ in 0..2 {
        ok(&mut check);
        let log = fs::read_to_string(s.0.join("trace")).unwrap();
        assert_eq!(log.matches("metadata").count(), 3, "{log}");
    }
    assert!(!s.slot(&app).join("build").exists());
    assert!(shared_slot(&s).join("build").exists());
}

#[test]
fn legacy_path_only_slot_is_never_built_in_but_remains_collectable() {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let s = Sandbox::new();
    let library = crate_at(&s, "library", "common", "", "pub fn value() {}");
    let app = crate_at(
        &s,
        "app",
        "client",
        "common={path='../library'}",
        "pub fn f() {common::value()}",
    )
    .canonicalize()
    .unwrap();
    enable(&s);
    let owner = app.to_str().unwrap();
    let mut hash = DefaultHasher::new();
    owner.hash(&mut hash);
    let legacy = s.0.join("cache/v1").join(format!("{:016x}", hash.finish()));
    fs::create_dir_all(legacy.join("build")).unwrap();
    fs::write(legacy.join("workspace"), owner).unwrap();
    let report = || {
        let out = ok(s.rba(&["consumers", "--json"]).current_dir(&library));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    assert_eq!(report()["unverified"], json!([owner]));
    ok(s.rba(&["cargo", "check"]).current_dir(&app));
    assert_eq!(report()["consumers"], json!([owner]));
    assert_eq!(report()["unverified"], json!([]));
    assert_eq!(fs::read_dir(legacy.join("build")).unwrap().count(), 0);
    age(&legacy.join("workspace"), 15);
    ok(&mut s.rba(&["gc", "--apply"]));
    assert!(!legacy.join("build").exists());
    assert!(shared_slot(&s).join("build").exists());
}

#[test]
fn doctor_checks_routes_without_reserving_slots_or_binding_names() {
    let s = Sandbox::new();
    crate_at(&s, "left", "common", "", "pub fn f(){}");
    crate_at(&s, "right", "common", "", "pub fn f(){}");
    let a = crate_at(&s, "a", "alpha", "common={path='../left'}", "pub fn f(){}");
    let b = crate_at(&s, "b", "beta", "common={path='../right'}", "pub fn f(){}");
    let inspect = |dir: &Path| {
        serde_json::from_slice::<Value>(&ok(s.rba(&["doctor", "--json"]).current_dir(dir)).stdout)
            .unwrap()
    };
    assert_eq!(inspect(&a)["route"], "private");
    assert!(!s.0.join("cache").exists());
    enable(&s);
    let first = inspect(&a);
    assert_eq!(first["route"], "shared");
    assert_eq!(fs::read_dir(s.0.join("cache/v1")).unwrap().count(), 1);
    ok(s.rba(&["cargo", "check"]).current_dir(&b));
    assert_eq!(first["build_dir"], json!(shared_slot(&s).join("build")));
    assert!(!s.slot(&b).join("build").exists());
    let conflict = inspect(&a);
    assert_eq!(conflict["route"], "private");
    assert!(
        conflict["reason"]
            .as_str()
            .unwrap()
            .contains("conflicting source")
    );
    assert!(s.slots(&a).is_empty());
    ok(s.rba(&["cargo", "check"]).current_dir(&a));
    assert_eq!(json!(s.slot(&a).join("build")), conflict["build_dir"]);
}

#[test]
fn clippy_isolates_same_named_projects_without_disabling_ordinary_sharing() {
    let s = Sandbox::new();
    let good = project(&s, "good");
    let bad = project(&s, "bad");
    fs::write(good.join("src/lib.rs"), "pub fn value(n:u8)->u8 { n }").unwrap();
    fs::write(bad.join("src/lib.rs"), "pub fn value(n:u8)->u8 { n + 0 }").unwrap();
    age(&bad.join("src/lib.rs"), 2);
    enable(&s);
    let diagnose = |dir: &Path, command: &str| -> Value {
        serde_json::from_slice(
            &ok(s
                .rba(&["doctor", "--json", "--", "cargo", command])
                .current_dir(dir))
            .stdout,
        )
        .unwrap()
    };
    let a = diagnose(&good, "clippy");
    let b = diagnose(&bad, "clippy");
    assert_eq!(a["route"], "private");
    assert_ne!(a["build_dir"], b["build_dir"]);
    let wrapped: Value = serde_json::from_slice(
        &ok(s
            .rba(&["doctor", "--json", "--", "cargo", "clippy"])
            .current_dir(&good)
            .env("RUSTC_WRAPPER", "/usr/bin/env"))
        .stdout,
    )
    .unwrap();
    assert_eq!(wrapped["route"], "private");
    assert_ne!(a["build_dir"], wrapped["build_dir"]);
    assert_eq!(diagnose(&good, "check")["route"], "shared");
    // cargo-clippy is an optional toolchain component.
    if !s
        .cmd("cargo")
        .args(["clippy", "--version"])
        .output()
        .unwrap()
        .status
        .success()
    {
        return;
    }
    let lint = |dir: &Path| {
        s.rba(&["cargo", "clippy", "--", "-D", "clippy::identity_op"])
            .current_dir(dir)
            .output()
            .unwrap()
    };
    assert!(lint(&good).status.success());
    let failed = lint(&bad);
    assert_eq!(failed.status.code(), Some(101));
    assert!(text(&failed.stderr).contains("identity_op"));
    assert!(Path::new(b["build_dir"].as_str().unwrap()).is_dir());
    assert!(lint(&good).status.success());
    for dir in [&good, &bad] {
        ok(s.rba(&["cargo", "check"]).current_dir(dir));
        assert!(!s.slot(dir).join("build").exists());
        assert_eq!(diagnose(dir, "check")["route"], "shared");
    }
    let report: Value = serde_json::from_slice(&ok(&mut s.rba(&["gc", "--json"])).stdout).unwrap();
    assert_eq!(
        report["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["clippy"] == true)
            .count(),
        2
    );
    let deps: Value =
        serde_json::from_slice(&ok(s.rba(&["consumers", "--json"]).current_dir(&bad)).stdout)
            .unwrap();
    assert_eq!(deps["unverified"], json!([]));
}

#[test]
fn temporary_compiler_wrappers_are_used_and_do_not_displace_the_shared_build() {
    use std::os::unix::fs::PermissionsExt;

    let s = Sandbox::new();
    let dir = project(&s, "owner");
    enable(&s);
    let command = || {
        let mut c = s.rba(&["cargo", "check", "--message-format=json"]);
        c.current_dir(&dir);
        c
    };
    let diagnose = || {
        let mut c = s.rba(&["doctor", "--json"]);
        c.current_dir(&dir);
        c
    };
    assert!(!fresh(&ok(&mut command()), "probe"));
    let original: Value = serde_json::from_slice(&ok(&mut diagnose()).stdout).unwrap();
    assert_eq!(original["route"], "shared");
    let log = s.0.join("invocations");
    let mut dirs = std::collections::BTreeSet::new();
    for (i, key) in [
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "CARGO_BUILD_RUSTC_WRAPPER",
        "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
    ]
    .iter()
    .enumerate()
    {
        let wrapper = s.0.join(format!("compiler wrapper {i}"));
        fs::write(
            &wrapper,
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$PROBE_LOG\"\nexec \"$@\"\n",
        )
        .unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
        let wrapped: Value = serde_json::from_slice(
            &ok(diagnose().env(key, &wrapper).env("PROBE_LOG", &log)).stdout,
        )
        .unwrap();
        assert_eq!(wrapped["route"], "private");
        let path = PathBuf::from(wrapped["build_dir"].as_str().unwrap());
        assert!(dirs.insert(path.clone()));
        assert!(!path.exists());
        fs::write(&log, "").unwrap();
        assert!(!fresh(
            &ok(command().env(key, &wrapper).env("PROBE_LOG", &log)),
            "probe"
        ));
        assert!(
            fs::read_to_string(&log)
                .unwrap()
                .contains("--crate-name probe")
        );
        assert!(path.is_dir());
        assert!(fresh(
            &ok(command().env(key, &wrapper).env("PROBE_LOG", &log)),
            "probe"
        ));
        let now: Value = serde_json::from_slice(&ok(&mut diagnose()).stdout).unwrap();
        assert_eq!(original["build_dir"], now["build_dir"]);
        assert!(fresh(&ok(&mut command()), "probe"));
    }
    let report: Value = serde_json::from_slice(&ok(&mut s.rba(&["gc", "--json"])).stdout).unwrap();
    assert_eq!(
        report["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["wrapped"] == true)
            .count(),
        4
    );
    let deps: Value =
        serde_json::from_slice(&ok(s.rba(&["consumers", "--json"]).current_dir(&dir)).stdout)
            .unwrap();
    assert_eq!(deps["unverified"], json!([]));
    // Evict one idle auxiliary slot. The pool and the other wrappers survive.
    let stale = dirs.pop_first().unwrap();
    age(&stale.parent().unwrap().join("workspace"), 16);
    ok(&mut s.rba(&["gc", "--apply"]));
    assert!(!stale.exists());
    assert!(dirs.iter().all(|d| d.is_dir()));
    assert!(fresh(&ok(&mut command()), "probe"));
}

#[test]
fn git_worktrees_with_build_scripts_keep_outputs_tests_and_plans_separate() {
    let s = Sandbox::new();
    let main = project(&s, "main");
    let other = s.0.join("trusted/linked branch");
    fs::write(main.join(".gitignore"), "/target/\n").unwrap();
    fs::write(main.join("build.rs"),r#"fn main(){
        println!("cargo:rerun-if-changed=build.rs");
        let out=std::env::var("OUT_DIR").unwrap();
        std::fs::write(format!("{out}/location"),std::env::var("CARGO_MANIFEST_DIR").unwrap()).unwrap();
    }"#).unwrap();
    let src = r#"#[test] fn built_here() {
        assert_eq!(env!("CARGO_MANIFEST_DIR"),include_str!(concat!(env!("OUT_DIR"),"/location")));
    }
    #[test] fn primary(){}"#;
    fs::write(main.join("src/lib.rs"), src).unwrap();
    ok(s.cmd("cargo").current_dir(&main).arg("generate-lockfile"));
    ok(s.cmd("git").current_dir(&main).args(["init", "-q"]));
    ok(s.cmd("git").current_dir(&main).args(["add", "."]));
    commit(&s, &main);
    ok(s.cmd("git")
        .current_dir(&main)
        .args(["worktree", "add", "--detach"])
        .arg(&other)
        .arg("HEAD"));
    fs::write(
        other.join("src/lib.rs"),
        src.replace("primary(){}", "linked(){panic!()}"),
    )
    .unwrap();
    for file in ["build.rs", "src/lib.rs", "Cargo.toml"] {
        age(&other.join(file), 2);
    }
    enable(&s);
    let mut out_dirs = std::collections::BTreeSet::new();
    for (dir, expected, warm) in [
        (&main, 0, false),
        (&other, 101, false),
        (&main, 0, true),
        (&other, 101, true),
    ] {
        let result = s
            .rba(&[
                "cargo",
                "test",
                "--locked",
                "--lib",
                "--message-format=json",
            ])
            .current_dir(dir)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(expected));
        let stdout = text(&result.stdout);
        assert!(stdout.contains("test built_here ... ok"), "{stdout}");
        assert_eq!(stdout.contains("test linked ... FAILED"), expected == 101);
        assert_eq!(stdout.contains("test primary ... ok"), expected == 0);
        assert_eq!(fresh(&result, "probe"), warm);
        let output = stdout
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|v| v["reason"] == "build-script-executed")
            .unwrap();
        let path = PathBuf::from(output["out_dir"].as_str().unwrap());
        assert!(path.starts_with(shared_slot(&s).join("build")));
        assert_eq!(out_dirs.insert(path), !warm);
    }
    assert_eq!(out_dirs.len(), 2);
    let plan: Value =
        serde_json::from_slice(&ok(s.rba(&["plan", "--json"]).current_dir(&other)).stdout).unwrap();
    assert_eq!(plan["command"], json!(["cargo", "test", "-p", "probe"]));
    let test = s
        .rba(&["test", "--affected"])
        .current_dir(&other)
        .output()
        .unwrap();
    assert_eq!(test.status.code(), Some(101));
    assert!(text(&test.stdout).contains("linked ... FAILED"));
    let main_plan: Value =
        serde_json::from_slice(&ok(s.rba(&["plan", "--json"]).current_dir(&main)).stdout).unwrap();
    assert_eq!(
        main_plan["command"],
        json!(["cargo", "test", "--workspace"])
    );
}

#[test]
fn rotating_dependency_versions_and_features_only_trims_part_of_the_shared_profile() {
    let s = Sandbox::new();
    let source = (0..240)
        .map(|i| format!("pub fn f{i}(v:u32)->u32 {{v + {i}}}\n"))
        .collect::<String>();
    let lib = crate_at(&s, "common", "common", "[features]\nextra=[]", &source);
    let app = |name| {
        crate_at(
            &s,
            name,
            name,
            "common={path='../common'}\n[features]\nextra=['common/extra']",
            &source,
        )
    };
    let (a, b) = (app("alpha"), app("beta"));
    enable(&s);
    let check = |dir: &Path, feature: &str| {
        let mut cmd = s.rba(&[
            "cargo",
            "check",
            "--offline",
            "--features",
            feature,
            "--message-format=json",
        ]);
        cmd.current_dir(dir).env("CARGO_INCREMENTAL", "1");
        cmd
    };
    let manifest = lib.join("Cargo.toml");
    let original = fs::read_to_string(&manifest).unwrap();
    for version in ["0.1.0", "0.1.1"] {
        fs::write(&manifest, original.replace("0.1.0", version)).unwrap();
        for feature in ["", "extra"] {
            assert!(!fresh(&ok(&mut check(&a, feature)), "common"));
            assert!(fresh(&ok(&mut check(&b, feature)), "common"));
        }
    }
    let view =
        || -> Value { serde_json::from_slice(&ok(&mut s.rba(&["gc", "--json"])).stdout).unwrap() };
    let before = view();
    let mib = 1 << 20;
    let total = before["managed_bytes"].as_u64().unwrap();
    assert!(total >= 2 * mib, "{before}");
    let budget = total / mib - 1;
    let limit = budget.to_string();
    let preview: Value = serde_json::from_slice(
        &ok(s
            .rba(&["gc", "--strict", "--json"])
            .env("RBA_MAX_MIB", &limit))
        .stdout,
    )
    .unwrap();
    let item = &preview["entries"][0];
    let expected = item["trim_paths"].as_array().unwrap();
    assert!(
        !expected.is_empty()
            && item["selected_bytes"].as_u64().unwrap()
                < item["incremental_bytes"].as_u64().unwrap()
    );
    let build = shared_slot(&s).join("build");
    let paths = expected
        .iter()
        .map(|v| build.join(v.as_str().unwrap()))
        .collect::<Vec<_>>();
    assert!(
        paths
            .iter()
            .all(|p| p.parent() == Some(&build.join("debug/incremental")) && p.is_dir())
    );
    let result = ok(check(&b, "extra")
        .env("RBA_MAX_MIB", &limit)
        .env("RBA_STRICT", "1"));
    assert!(fresh(&result, "common") && fresh(&result, "beta"));
    assert!(paths.iter().all(|p| !p.exists()));
    assert!(view()["managed_bytes"].as_u64().unwrap() <= budget * mib);
    let warm = ok(&mut check(&a, "extra"));
    assert!(fresh(&warm, "common") && fresh(&warm, "alpha"));
    println!(
        "{} managed bytes, {} incremental bytes, trimmed {} crate directories ({} bytes)",
        before["managed_bytes"],
        item["incremental_bytes"],
        paths.len(),
        item["selected_bytes"]
    );
}
