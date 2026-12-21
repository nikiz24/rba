//! Bounded, opt-in inspection of a mixed application repository. No project
//! code, package manager, build script or user-supplied command is executed.
use crate::Result;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env, fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

const MAX_DIRS: usize = 96;
const MAX_ENTRIES: usize = 4096;
const MAX_COMPONENTS: usize = 64;
const MAX_OUTPUTS: usize = 128;

// SessionStart should never walk a repository or parse a project file.
// A few direct probes suffice to offer the opt-in planner at a mixed root.
pub(crate) fn mixed_root(root: &Path, has_cargo: bool) -> bool {
    let marker = |name: &str| {
        root.join(name)
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
    };
    let client = [
        "package.json",
        "tauri.conf.json",
        "android/settings.gradle",
        "android/settings.gradle.kts",
        "web/package.json",
        "frontend/package.json",
        "apps/web/package.json",
        "ios/Package.swift",
    ]
    .iter()
    .any(|p| marker(p))
        || ["ios", "apps/ios", "apps/android"]
            .iter()
            .any(|name| root.join(name).symlink_metadata().is_ok_and(|m| m.is_dir()));
    client
        && (has_cargo
            || [
                "core/Cargo.toml",
                "rust/Cargo.toml",
                "backend/Cargo.toml",
                "crates/core/Cargo.toml",
                "src-tauri/Cargo.toml",
                "apps/desktop/src-tauri/Cargo.toml",
            ]
            .iter()
            .any(|p| marker(p)))
}

struct Component {
    kind: &'static str,
    dir: PathBuf,
    marker: PathBuf,
    outputs: Vec<PathBuf>,
    checks: Vec<&'static str>,
}

#[derive(Default)]
pub(crate) struct Discovery {
    components: Vec<Component>,
    pub outputs: BTreeSet<PathBuf>,
    dirs: usize,
    entries: usize,
    skipped: usize,
    truncated: bool,
}

fn web_checks(path: &Path) -> io::Result<Vec<&'static str>> {
    // Only known script names leave this function. Never return script text.
    let mut buf = Vec::new();
    fs::File::open(path)?.take(65537).read_to_end(&mut buf)?;
    if buf.len() > 65536 {
        return Err(io::Error::other("large package.json"));
    }
    let package: Value = serde_json::from_slice(&buf)?;
    Ok(["typecheck", "check", "lint", "test", "build"]
        .into_iter()
        .filter(|name| package["scripts"][*name].is_string())
        .collect())
}

fn real_output(root: &Path, relative: &str) -> io::Result<bool> {
    let mut path = root.to_path_buf();
    for part in Path::new(relative).components() {
        path.push(part);
        match path.symlink_metadata() {
            Ok(m) if m.is_symlink() => return Err(io::Error::other("symlink in output path")),
            Ok(m) if m.is_dir() => (),
            Ok(_) => return Ok(false),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

impl Discovery {
    pub fn scan() -> Result<Self> {
        let root = env::current_dir()?;
        let mut scan = Self::default();
        scan.inspect(&root, Path::new(""), 0)?;
        Ok(scan)
    }

    fn inspect(&mut self, root: &Path, dir: &Path, depth: usize) -> io::Result<()> {
        if self.dirs >= MAX_DIRS || self.entries >= MAX_ENTRIES {
            self.truncated = true;
            return Ok(());
        }
        self.dirs += 1;
        let absolute = root.join(dir);
        let mut children = BTreeSet::new();
        let mut markers = BTreeSet::new();
        for item in fs::read_dir(&absolute)? {
            if self.entries >= MAX_ENTRIES {
                self.truncated = true;
                break;
            }
            self.entries += 1;
            let item = item?;
            let Ok(name) = item.file_name().into_string() else {
                self.skipped += 1;
                continue;
            };
            let ty = item.file_type()?;
            if ty.is_file()
                && matches!(
                    name.as_str(),
                    "Cargo.toml"
                        | "package.json"
                        | "Package.swift"
                        | "tauri.conf.json"
                        | "tauri.conf.json5"
                        | "Tauri.toml"
                        | "settings.gradle"
                        | "settings.gradle.kts"
                        | "build.gradle"
                        | "build.gradle.kts"
                        | "AndroidManifest.xml"
                )
            {
                markers.insert(name);
            } else if ty.is_dir() {
                if name.ends_with(".xcodeproj") || name.ends_with(".xcworkspace") {
                    markers.insert(name);
                } else if !name.starts_with('.')
                    && !matches!(
                        name.as_str(),
                        "node_modules"
                            | "target"
                            | "dist"
                            | "build"
                            | "out"
                            | "DerivedData"
                            | "Pods"
                            | "vendor"
                            | "src"
                            | "tests"
                            | "test"
                            | "examples"
                            | "docs"
                            | "assets"
                            | "public"
                            | "resources"
                            | "coverage"
                            | "generated"
                    )
                    && depth < 4
                    && (depth == 0
                        || matches!(
                            dir.file_name().and_then(|p| p.to_str()),
                            Some(
                                "apps"
                                    | "packages"
                                    | "crates"
                                    | "clients"
                                    | "platforms"
                                    | "mobile"
                                    | "native"
                                    | "src-tauri"
                                    | "gen"
                                    | "desktop"
                                    | "bindings"
                                    | "frontend"
                                    | "backend"
                            )
                        )
                        || matches!(
                            name.as_str(),
                            "ios"
                                | "android"
                                | "web"
                                | "src-tauri"
                                | "rust"
                                | "core"
                                | "gen"
                                | "apple"
                        ))
                {
                    children.insert(name);
                }
            }
        }
        let marker = |names: &[&str]| names.iter().find_map(|name| markers.get(*name));
        if let Some(file) = marker(&["Cargo.toml"]) {
            self.add(root, dir, file, "rust", &["target"], vec!["cargo_tests"]);
        }
        if let Some(file) = marker(&["tauri.conf.json", "tauri.conf.json5", "Tauri.toml"]) {
            self.add(
                root,
                dir,
                file,
                "tauri",
                &[],
                vec!["frontend_build", "rust_commands", "app_smoke"],
            );
        }
        if let Some(file) = marker(&[
            "settings.gradle.kts",
            "settings.gradle",
            "build.gradle.kts",
            "build.gradle",
            "AndroidManifest.xml",
        ]) {
            let android = dir.file_name().is_some_and(|s| s == "android")
                || markers.contains("AndroidManifest.xml")
                || real_output(&absolute, "app/src/main").unwrap_or(false)
                    && absolute
                        .join("app/src/main/AndroidManifest.xml")
                        .symlink_metadata()
                        .is_ok_and(|m| m.is_file());
            let (kind, checks) = if android {
                ("android", vec!["jni_bindings", "abi_build", "app_tests"])
            } else {
                ("gradle", vec!["gradle_tests"])
            };
            self.add(
                root,
                dir,
                file,
                kind,
                &[".gradle", ".cxx", "build", "app/build", "app/.cxx"],
                checks,
            );
        }
        if let Some(file) = markers
            .iter()
            .find(|s| s.ends_with(".xcworkspace"))
            .or_else(|| markers.iter().find(|s| s.ends_with(".xcodeproj")))
            .or_else(|| marker(&["Package.swift"]))
        {
            let (kind, checks) = if dir.file_name().is_some_and(|s| s == "ios") {
                (
                    "ios",
                    vec!["swift_bindings", "device_and_simulator_build", "app_tests"],
                )
            } else {
                ("apple", vec!["swift_bindings", "apple_tests"])
            };
            self.add(
                root,
                dir,
                file,
                kind,
                &[".build", "build", "DerivedData"],
                checks,
            );
        }
        if let Some(file) = marker(&["package.json"]) {
            let checks = web_checks(&absolute.join(file)).unwrap_or_else(|_| {
                self.skipped += 1;
                Vec::new()
            });
            self.add(
                root,
                dir,
                file,
                "web",
                &[
                    "node_modules",
                    "dist",
                    "build",
                    ".next",
                    ".nuxt",
                    ".svelte-kit",
                    ".vite",
                ],
                checks,
            );
        }
        for child in children {
            if self.truncated {
                break;
            }
            if self.inspect(root, &dir.join(child), depth + 1).is_err() {
                self.skipped += 1;
            }
        }
        Ok(())
    }

    fn add(
        &mut self,
        root: &Path,
        dir: &Path,
        marker: &str,
        kind: &'static str,
        candidates: &[&str],
        checks: Vec<&'static str>,
    ) {
        if self.components.len() >= MAX_COMPONENTS {
            self.truncated = true;
            return;
        }
        let mut outputs = Vec::new();
        for relative in candidates {
            if self.outputs.len() >= MAX_OUTPUTS {
                self.truncated = true;
                break;
            }
            match real_output(&root.join(dir), relative) {
                Ok(true) => {
                    let out = dir.join(relative);
                    self.outputs.insert(root.join(&out));
                    outputs.push(out);
                }
                Ok(false) => (),
                Err(_) => self.skipped += 1,
            }
        }
        self.components.push(Component {
            kind,
            dir: dir.to_owned(),
            marker: dir.join(marker),
            outputs,
            checks,
        });
    }

    pub fn complete(&self) -> bool {
        self.skipped == 0 && !self.truncated
    }

    pub fn summary(&self) -> Value {
        json!({"directories_checked":self.dirs,"entries_checked":self.entries,"skipped":self.skipped,
            "truncated":self.truncated,"components":self.components.len(),"output_directories":self.outputs.len()})
    }
}

// This is an ordering hint, never an assertion that another application is
// unaffected. A change outside the known app source types stays broad.
fn source_kind(path: &Path) -> Option<&'static str> {
    if path.iter().any(|p| {
        matches!(
            p.to_str(),
            Some("bindings" | "ffi" | "generated" | "jni" | "uniffi")
        )
    }) || path.file_name()?.to_str()?.ends_with(".d.ts")
    {
        return None;
    }
    match path.extension()?.to_str()? {
        "swift" | "m" | "mm" => Some("apple"),
        "kt" | "java" => Some("android"),
        "js" | "jsx" | "ts" | "tsx" | "css" | "scss" | "html" | "vue" | "svelte" => Some("web"),
        _ => None,
    }
}

fn priority(scan: &Discovery, inputs: Result<Vec<String>>) -> (BTreeSet<usize>, Option<String>) {
    let mut direct = BTreeSet::new();
    let paths = match inputs {
        Ok(paths) if !paths.is_empty() => paths,
        Ok(_) => return (direct, Some("no_changes".into())),
        Err(_) => return (direct, Some("changes_unavailable".into())),
    };
    if !scan.complete() {
        return (direct, Some("incomplete_discovery".into()));
    }
    for path in paths {
        let path = Path::new(&path);
        let Some(language) = source_kind(path) else {
            return (direct, Some("rust_or_shared_input".into()));
        };
        let mut matched = false;
        for (i, component) in scan.components.iter().enumerate() {
            if (component.kind == language || (language == "apple" && component.kind == "ios"))
                && path.starts_with(&component.dir)
            {
                matched = true;
                direct.insert(i);
            }
        }
        if !matched {
            return (direct, Some("unclassified_input".into()));
        }
    }
    (direct, None)
}

pub fn preview(inputs: Result<Vec<String>>, source: &str, json: bool) -> Result<()> {
    let scan = Discovery::scan()?;
    let change_error = inputs.as_ref().err().map(ToString::to_string);
    let (direct, broad) = priority(&scan, inputs);
    let mut order = (0..scan.components.len()).collect::<Vec<_>>();
    order.sort_by_key(|i| !direct.contains(i));
    let mut components = Vec::new();
    for i in order {
        let app = &scan.components[i];
        let priority = if broad.is_some() || direct.contains(&i) {
            "first"
        } else {
            "follow_up"
        };
        let dir = if app.dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            &app.dir
        };
        if json {
            components.push(json!({"kind":app.kind,"directory":dir,"marker":app.marker,
                "priority":priority,"checks":app.checks,"outputs":app.outputs}));
        } else {
            println!(
                "{priority:9} {:8} {dir:?}  {}",
                app.kind,
                app.checks.join(", ")
            );
        }
    }
    if json {
        println!(
            "{}",
            json!({"scope":"apps","preview_only":true,"preserve_ci":true,"change_source":source,
            "broad_reason":broad,"discovery":scan.summary(),"components":components,
            "complete":scan.complete() && change_error.is_none() && !scan.components.is_empty(),
            "change_error":change_error,"review_required":true})
        );
    } else {
        if let Some(error) = change_error {
            eprintln!("rba: {error}");
        }
        if let Some(reason) = broad {
            println!("Review all detected components ({reason}).");
        }
        println!(
            "{} detected. Review bindings and keep app and CI tests.",
            scan.components.len()
        );
    }
    Ok(())
}
