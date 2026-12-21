use super::*;

fn package(s: &Sandbox, name: &str, src: &str) -> PathBuf {
    let root = s.0.join("projects").join(name);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2021'\n"),
    )
    .unwrap();
    fs::write(root.join("src/lib.rs"), src).unwrap();
    root
}

fn report(s: &Sandbox, args: &[&str]) -> Value {
    let output = ok(s.rba(&["reuse", "--json"]).args(args).env("PATH", ""));
    assert!(output.stderr.is_empty());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn renamed_copies_keep_literal_boundaries_qualifiers_and_locations() {
    let s = Sandbox::new();
    let first = package(
        &s,
        "alpha",
        r##"// fn pretend() {}
pub fn normalize(input: &str) -> String {
    input.trim().to_lowercase().replace(" ", r#"}//"#)
}
impl Example { fn ignore() {} }
mod hidden { fn ignore() {} }
"##,
    );
    let other = r##"fn convert(input:&str)->String{input./* } */trim().to_lowercase().replace(" ",r#"}//"#)}"##;
    package(
        &s,
        "beta",
        &[
            other.to_owned(),
            other.replace("convert", "different").replace("}//", "} //"),
            format!("unsafe {other}"),
            format!("async {other}"),
            format!("const {other}"),
            format!("extern \"C\" {other}"),
            format!("extern \"system\" {other}"),
        ]
        .join("\n"),
    );
    let results = report(&s, &["projects/beta", "projects/alpha", "projects/alpha"]);
    assert_eq!(results["projects_visited"], 2);
    assert_eq!(results["mode"], "similar_functions");
    assert_eq!(results["review_required"], true);
    assert_eq!(results["incomplete"], false);
    let groups = results["results"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["count"], 2);
    let locations = &groups[0]["locations"];
    assert_eq!(
        locations[0],
        json!({"name":"normalize","line":2,"end_line":4,"path":first.canonicalize().unwrap().join("src/lib.rs")})
    );
    assert_eq!(locations[1]["name"], "convert");
    assert!(!results.to_string().contains("to_lowercase"));
    let current = ok(s
        .rba(&["reuse", "--json", "--find", "norm"])
        .current_dir(first.join("src"))
        .env("PATH", ""));
    let found: Value = serde_json::from_slice(&current.stdout).unwrap();
    assert_eq!(found["mode"], "name_search");
    assert_eq!(found["results"], json!([locations[0]]));
    assert_eq!(
        report(&s, &["projects/alpha", "--find", "ignore"])["results"],
        json!([])
    );
    assert!(!s.0.join("cache").exists());
    assert!(!first.join("Cargo.lock").exists());
}

#[test]
fn ambiguous_signature_does_not_end_at_a_const_argument() {
    let s = Sandbox::new();
    package(
        &s,
        "alpha",
        r#"pub struct N<const X:usize>(pub usize);
pub fn first() -> N<{ 1+2+3+4+5+6+7+8 }> { N(123) }
pub fn second() -> N<{ 1+2+3+4+5+6+7+8 }> { N(987) }
pub fn third() -> u8 { 42 }
"#,
    );
    let hints = report(&s, &["projects/alpha"]);
    assert_eq!(hints["results"], json!([]));
    assert_eq!(hints["incomplete"], true);
    assert_eq!(hints["skipped"], 2);
    let names = report(&s, &["projects/alpha", "--find", "third"]);
    assert_eq!(names["results"][0]["line"], 4);
}

#[test]
fn reports_partial_coverage_and_rejects_invalid_options() {
    let s = Sandbox::new();
    let fns = (0..15)
        .map(|i| format!("fn item_{i}(n:u32)->u32 {{ n.min(12).max(3) + 1 }}\n"))
        .collect::<String>();
    let a = package(&s, "alpha", &fns);
    fs::write(a.join("src/large.rs"), vec![b' '; 256 * 1024 + 1]).unwrap();
    let hints = report(&s, &["projects/alpha"]);
    assert_eq!(hints["files_read"], 1);
    assert_eq!(hints["skipped"], 1);
    assert_eq!(hints["truncated"], true);
    assert_eq!(hints["incomplete"], true);
    assert_eq!(hints["results"][0]["count"], 15);
    assert_eq!(
        hints["results"][0]["locations"].as_array().unwrap().len(),
        6
    );
    let names = report(&s, &["projects/alpha", "--find", "item_"]);
    assert_eq!(names["truncated"], true);
    assert_eq!(names["results"].as_array().unwrap().len(), 12);
    for args in [
        &["--find", "--json"][..],
        &["--find"],
        &["--json", "--json"],
        &["--observed"],
        &["--apply"],
        &["projects"],
    ] {
        let out = s.rba(&["reuse"]).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
    }
}

#[cfg(unix)]
#[test]
fn no_symlinks_at_entry_or_inside_sources() {
    use std::os::unix::fs::symlink;
    let s = Sandbox::new();
    let a = package(&s, "alpha", "pub fn local() {}");
    let b = package(&s, "beta", "pub fn outside() {}");
    symlink(&b, s.0.join("link")).unwrap();
    symlink(b.parent().unwrap(), s.0.join("parent")).unwrap();
    symlink(b.join("src/lib.rs"), a.join("src/alias.rs")).unwrap();
    symlink(b.join("src"), a.join("src/sub")).unwrap();
    for path in ["link", "parent/beta"] {
        let out = s.rba(&["reuse", path, "--json"]).output().unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
    }
    let result = report(&s, &["projects/alpha", "--find", "outside"]);
    assert_eq!(result["results"], json!([]));
    assert_eq!(result["skipped"], 2);
    assert_eq!(result["incomplete"], true);
}

#[cfg(unix)]
#[test]
fn from_copies_to_shared_library_with_observed_consumers() {
    let s = Sandbox::new();
    let helper =
        "pub fn normalize(s:&str)->String { s.trim().to_ascii_lowercase().replace(' ', \"-\") }";
    let case = "#[test] fn check(){ assert_eq!(normalize(\" A B \"), \"a-b\"); }";
    let apps = ["alpha", "beta"].map(|name| package(&s, name, &format!("{helper}\n{case}")));
    package(&s, "unseen", helper);
    ok(&mut s.rba(&["share", "--root", "projects"]));
    let run = |app: &Path| {
        ok(s.rba(&[
            "cargo",
            "test",
            "--lib",
            "--offline",
            "--message-format=json",
        ])
        .current_dir(app))
    };
    for app in &apps {
        assert!(text(&run(app).stdout).contains("test check ... ok"));
    }
    let hints = report(&s, &["--observed"]);
    assert_eq!(hints["projects_visited"], 2);
    assert!(!hints.to_string().contains("unseen"));
    assert!(
        hints["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["count"] == 2 && v["locations"][0]["name"] == "normalize")
    );
    // Only the fixture author performs the extraction. RBA merely reports candidates.
    let library = package(&s, "common", helper);
    for (i, app) in apps.iter().enumerate() {
        File::options()
            .append(true)
            .open(app.join("Cargo.toml"))
            .unwrap()
            .write_all(b"[dependencies]\ncommon={path='../common'}\n")
            .unwrap();
        fs::write(
            app.join("src/lib.rs"),
            format!("use common::normalize;\n{case}"),
        )
        .unwrap();
        let stale = report(&s, &["--observed"]);
        assert_eq!(stale["unverified_projects"], 1);
        assert_eq!(stale["incomplete"], true);
        let out = run(app);
        let log = text(&out.stdout);
        assert!(log.contains("test check ... ok"));
        assert!(
            log.lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .any(|msg| msg["reason"] == "compiler-artifact"
                    && msg["target"]["name"] == "common"
                    && msg["fresh"] == (i > 0)),
            "{log}"
        );
    }
    assert_eq!(report(&s, &["--observed"])["results"], json!([]));
    let found = report(&s, &["--observed", "--find", "normalize"]);
    assert_eq!(found["projects_visited"], 3);
    assert_eq!(found["results"].as_array().unwrap().len(), 1);
    let consumers: Value =
        serde_json::from_slice(&ok(s.rba(&["consumers", "--json"]).arg(library)).stdout).unwrap();
    assert_eq!(
        consumers["consumers"],
        json!(apps.map(|p| p.canonicalize().unwrap()))
    );
    assert_eq!(consumers["unverified"], json!([]));
}

#[test]
fn empty_workspace_suggests_member_paths_and_small_helpers_are_found() {
    let s = Sandbox::new();
    package(
        &s,
        "one",
        "fn lower(s:&str)->String{ s.trim().to_lowercase() }",
    );
    package(
        &s,
        "two",
        "fn key(s:&str)->String{ s.trim().to_lowercase() }",
    );
    fs::write(
        s.0.join("projects/Cargo.toml"),
        "[workspace]\nmembers=['one','two']\n",
    )
    .unwrap();
    let empty = report(&s, &["projects"]);
    assert_eq!(empty["incomplete"], true);
    assert!(empty["hint"].as_str().unwrap().contains("members"));
    let found = report(&s, &["projects/one", "projects/two"]);
    assert_eq!(found["results"][0]["count"], 2);
}

#[test]
fn name_search_stops_after_proving_truncation_and_keeps_raw_names() {
    let s = Sandbox::new();
    let functions = (0..13)
        .map(|i| format!("pub fn r#query_{i}() {{}}\n"))
        .collect::<String>();
    let dir = package(&s, "alpha", &functions);
    for i in 0..4 {
        fs::write(dir.join(format!("src/other_{i}.rs")), &functions).unwrap();
    }
    let result = report(&s, &["projects/alpha", "--find", "query_"]);
    assert_eq!(result["truncated"], true);
    assert_eq!(result["incomplete"], true);
    assert_eq!(result["files_read"], 1);
    assert_eq!(result["results"].as_array().unwrap().len(), 12);
    assert_eq!(result["results"][11]["name"], "r#query_11");
}

#[test]
fn optional_nested_scan_returns_inline_modules_and_receivers_without_source() {
    let s = Sandbox::new();
    package(
        &s,
        "mobile",
        r#"
mod web {
    mod bindings {
        fn normalize(value: i32)->i32 { value.saturating_add(42).max(7) }
        impl<T> Adapter<T> { fn convert(value: i32)->i32 { value.saturating_add(42).max(7) } }
        impl Proxy for Other { fn normalize(value: i32)->i32 { value.saturating_add(41).max(7) } }
        macro_rules! x { () => { fn normalize() {} } }
    }
}
impl (u8,u8) { fn unsupported() {} }
"#,
    );
    let paths = ["projects/mobile", "--nested"];
    let out = report(&s, &paths);
    assert_eq!(out["results"].as_array().unwrap().len(), 1, "{out}");
    let hits = &out["results"][0]["locations"];
    assert_eq!(hits[0]["module"], "web::bindings");
    assert!(hits[0]["receiver"].is_null());
    assert_eq!(hits[1]["receiver"], "Adapter");
    assert_eq!(hits[1]["line"], 5);
    assert_eq!(out["skipped_scopes"], 1);
    assert_eq!(out["review_required"], true);
    assert!(!out.to_string().contains("saturating_add"));
    let out = report(&s, &["projects/mobile", "--nested", "--find", "normalize"]);
    assert_eq!(out["results"].as_array().unwrap().len(), 2);
    assert_eq!(out["results"][1]["receiver"], "Other");
}
