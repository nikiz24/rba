use super::*;

fn doctor(s: &Sandbox, dir: &Path, args: &[&str]) -> Value {
    let out = ok(s
        .rba(&["doctor", "--json", "--", "cargo"])
        .args(args)
        .current_dir(dir));
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn doctor_explains_bypasses_and_never_runs_the_command() {
    let s = Sandbox::new();
    let dir = s.workspace("app");
    for args in [
        &["clean"][..],
        &["nextest", "run"],
        &["+nightly", "test"],
        &["test", "--workspace", "--target-dir", "alt"],
        &["check", "--config=build.jobs=4"],
        &["build", "--manifest-path=other.toml"],
        &["build", "--help"],
        &["test", "-Zunstable-options"],
    ] {
        assert_eq!(doctor(&s, &dir, args)["route"], "native", "{args:?}");
    }
    let route = doctor(&s, &dir, &["run", "--", "--config=foo", "--target-dir=alt"]);
    assert_eq!(route["route"], "private");
    assert!(!s.0.join("cache").exists());
    assert!(!dir.join("alt").exists());
}

#[test]
fn run_keeps_program_flags_output_and_status() {
    let s = Sandbox::new();
    let dir = s.workspace("app");
    fs::write(
        dir.join("cli/src/main.rs"),
        r#"fn main() {
        println!("{}",std::env::args().skip(1).collect::<Vec<_>>().join("|"));
        std::process::exit(37);
    }"#,
    )
    .unwrap();
    let args = [
        "run",
        "-q",
        "-p",
        "cli",
        "--",
        "--target-dir",
        "custom",
        "--config",
        "a b",
        "--profile=other",
    ];
    let out = s
        .rba(&["cargo"])
        .args(args)
        .current_dir(&dir)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(37), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout).trim(),
        "--target-dir|custom|--config|a b|--profile=other"
    );
    assert!(s.slot(&dir).join("build").exists());
}

#[test]
fn native_custom_profiles_and_target_triples_are_reused() {
    let s = Sandbox::new();
    let host = ok(s.cmd("rustc").arg("-vV"));
    let triple = text(&host.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("host: "))
        .unwrap()
        .to_owned();
    for (i, options) in [
        vec!["--profile", "quick"],
        vec!["--profile=quick", "--target", &triple],
        vec!["--target", &triple],
    ]
    .into_iter()
    .enumerate()
    {
        let dir = s.workspace(&format!("app{i}"));
        File::options()
            .append(true)
            .open(dir.join("Cargo.toml"))
            .unwrap()
            .write_all(b"\n[profile.quick]\ninherits='dev'\n")
            .unwrap();
        let mut args = vec!["check", "--locked", "-p", "codec", "--message-format=json"];
        args.extend(options);
        ok(s.cmd("cargo").args(&args).current_dir(&dir));
        assert_eq!(doctor(&s, &dir, &args)["route"], "native");
        let out = ok(s.rba(&["cargo"]).args(&args).current_dir(&dir));
        assert!(text(&out.stdout).contains("\"fresh\":true"));
        assert!(!s.slot(&dir).join("build").exists());
    }
}

#[cfg(unix)]
#[test]
fn unchanged_inline_configuration_skips_metadata_but_never_overrides_jobs() {
    let s = Sandbox::new();
    let root = s.workspace("cfg");
    let path = root.join(".cargo/config.toml");
    fs::create_dir(root.join(".cargo")).unwrap();
    fs::write(&path, "[build]\njobs=1\n[alias]\nci='test --workspace'\n").unwrap();
    let mut command = traced_cargo(&s, &root, &["cargo", "check", "--locked", "-q"]);
    let log = || fs::read_to_string(s.0.join("trace")).unwrap();
    ok(&mut command);
    ok(&mut command);
    assert_eq!(log(), "metadata\n,\n,\n");
    fs::write(&path, "[build]\njobs=2\n").unwrap();
    ok(&mut command);
    assert_eq!(log().matches("metadata").count(), 2);
    fs::write(&path, "[build]\ntarget-dir='external'\n").unwrap();
    ok(&mut command);
    assert!(root.join("external/debug").is_dir());
    assert_eq!(log().matches("metadata").count(), 3);
    fs::write(&path, "# include: conservative fallback\n[build]\njobs=1\n").unwrap();
    ok(&mut command);
    ok(&mut command);
    assert_eq!(log().matches("metadata").count(), 5);
}

#[cfg(unix)]
#[test]
fn cargo_run_preserves_non_utf8_program_arguments() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let s = Sandbox::new();
    let dir = s.workspace("os_args");
    fs::write(
        dir.join("cli/src/main.rs"),
        r#"fn main(){
        let arg=std::env::args_os().nth(1).unwrap();
        println!("{:?}",arg.as_encoded_bytes());
    }"#,
    )
    .unwrap();
    let arg = OsStr::from_bytes(b"a\xffb");
    let flags = ["run", "--quiet", "-p", "cli", "--"];
    let native = ok(s
        .cmd("cargo")
        .args(flags)
        .arg(arg)
        .current_dir(&dir)
        .env("CARGO_TARGET_DIR", s.0.join("native")));
    let wrapped = ok(s.rba(&["cargo"]).args(flags).arg(arg).current_dir(&dir));
    assert_eq!(native.stdout, wrapped.stdout);
    assert_eq!(text(&wrapped.stdout).trim(), "[97, 255, 98]");
    assert!(s.slot(&dir).join("build").exists());
}

#[cfg(unix)]
#[test]
fn requested_output_survives_the_rtk_entry_point() {
    use std::{env, os::unix::fs::PermissionsExt};
    let s = Sandbox::new();
    let root = s.workspace("output");
    let fake = s.0.join("rtk");
    fs::write(&fake, "#!/bin/sh\necho unexpected-summary\nexit 73\n").unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    let path = env::join_paths(
        std::iter::once(s.0.clone()).chain(env::split_paths(&env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let run = |args: &[&str]| {
        ok(s.rba(&["rtk", "cargo"])
            .args(args)
            .env("PATH", &path)
            .current_dir(&root))
    };
    let output = run(&["check", "--workspace", "--message-format=json"]);
    let messages = text(&output.stdout)
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(messages.last().unwrap()["reason"], "build-finished");
    assert_eq!(
        messages
            .iter()
            .filter(|m| m["reason"] == "compiler-artifact")
            .count(),
        4
    );
    fs::write(
        root.join("other/src/lib.rs"),
        r#"#[test] fn output_case(){ println!("VISIBLE"); }"#,
    )
    .unwrap();
    let list = run(&["test", "-p", "other", "--lib", "--", "--list"]);
    assert!(text(&list.stdout).contains("output_case: test"));
    let run_test = run(&["test", "-p", "other", "--lib", "--", "--nocapture"]);
    assert!(text(&run_test.stdout).contains("VISIBLE"));
    let normal = s
        .rba(&["rtk", "cargo", "check"])
        .env("PATH", &path)
        .current_dir(&root)
        .output()
        .unwrap();
    assert_eq!(normal.status.code(), Some(73));
}

#[test]
fn explicit_manifest_in_a_hybrid_repo_is_diagnosed_from_callers_directory() {
    let s = Sandbox::new();
    let dir = s.workspace("Rust Core");
    let manifest = dir.join("Cargo.toml");
    fs::create_dir(dir.join(".cargo")).unwrap();
    fs::write(
        dir.join(".cargo/config.toml"),
        "[build]\ntarget-dir='mobile-out'",
    )
    .unwrap();
    for args in [
        vec!["check", "--manifest-path", "./Rust Core/Cargo.toml"],
        vec!["check", "--manifest-path=Rust Core/Cargo.toml"],
        vec!["check", "--manifest-path", manifest.to_str().unwrap()],
    ] {
        let route = doctor(&s, &s.0, &args);
        assert_eq!(route["route"], "native");
        assert_eq!(route["reason_code"], "explicit_manifest_path");
        assert_eq!(route["workspace"], json!(dir.canonicalize().unwrap()));
        assert_eq!(
            route["target"],
            json!(dir.canonicalize().unwrap().join("target"))
        );
    }
    let args = ["check", "--manifest-path", "./Rust Core/Cargo.toml"];
    let inspect = |options: &[&str]| -> Value {
        serde_json::from_slice(
            &ok(s
                .rba(&["doctor", "--json", "--", "cargo"])
                .args(args)
                .args(options)
                .env("RBA_MANIFEST_PRIVATE", "1"))
            .stdout,
        )
        .unwrap()
    };
    let info = inspect(&[]);
    assert_eq!(info["route"], "private", "{info}");
    for conflict in [
        "--target-dir=alt",
        "--config=build.jobs=3",
        "--manifest-path=another",
    ] {
        assert_eq!(inspect(&[conflict])["route"], "native");
    }
    assert!(!s.0.join("cache").exists());
    ok(s.rba(&["cargo"])
        .args(args)
        .env("RBA_MANIFEST_PRIVATE", "1"));
    assert_eq!(info["build_dir"], json!(s.slot(&dir).join("build")));
    assert!(!dir.join("mobile-out").exists());
    ok(s.rba(&["cargo"]).args(args));
    fs::remove_file(dir.join(".cargo/config.toml")).unwrap();
    let status: Value =
        serde_json::from_slice(&ok(s.rba(&["status", "--json"]).current_dir(&dir)).stdout).unwrap();
    assert_eq!(
        status["possible_duplicates"][0]["managed"],
        info["build_dir"]
    );
}

#[test]
fn changes_json_reuses_git_selection_offline_without_changing_test_commands() {
    let s = Sandbox::new();
    let root = s.workspace("repo");
    fs::write(root.join("codec/src/lib.rs"), "pub fn value()->u8{3}").unwrap();
    let plan = |args: &[&str]| -> Value {
        serde_json::from_slice(&ok(s.rba(&["plan", "--json"]).args(args).current_dir(&root)).stdout)
            .unwrap()
    };
    let git = plan(&[]);
    assert_eq!(git["change_source"], "git");
    fs::remove_dir_all(root.join(".git")).unwrap();
    let changes = |paths: Value| -> Value {
        fs::write(root.join("list.json"), paths.to_string()).unwrap();
        plan(&["--changes-json", "list.json"])
    };
    let selected = changes(json!(["codec/src/lib.rs"]));
    assert_eq!(selected["change_source"], "explicit");
    assert_eq!(selected["command"], git["command"]);
    assert_eq!(selected["scope"], "packages", "{selected}");
    assert_eq!(
        changes(json!(["other/src/old.rs", "cli/src/new.rs"]))["changed_packages"],
        json!(["cli", "other"])
    );
    for paths in [
        json!([]),
        json!(["codec/src/../../other/src/lib.rs"]),
        json!(["/tmp/src/lib.rs"]),
        json!(["codec/src/lib.rs", "web/package.json"]),
        json!(["Cargo.lock"]),
        json!(["unknown.rs"]),
        json!({}),
    ] {
        assert_eq!(changes(paths)["scope"], "workspace");
    }
    for args in [&["test", "--affected"][..], &["plan", "--base", "HEAD"]] {
        assert_eq!(
            s.rba(args)
                .current_dir(&root)
                .args(["--changes-json", "list.json"])
                .output()
                .unwrap()
                .status
                .code(),
            Some(2)
        );
    }
    assert!(!s.0.join("cache").exists());
}
