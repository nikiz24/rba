use crate::{Result, layout::Layout};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    io::Read,
    path::{Component, Path},
    process::Command,
};

struct Packages {
    changed: BTreeSet<String>,
    selected: BTreeSet<String>,
}

pub struct Plan {
    packages: Option<Packages>,
    pub args: Vec<String>,
    pub layout: Option<Layout>,
    reason: String,
    source: &'static str,
    json: bool,
}

impl Plan {
    pub fn print(&self) {
        if self.json {
            let command = std::iter::once("cargo")
                .chain(self.args.iter().map(String::as_str))
                .collect::<Vec<_>>();
            // Null means the entire workspace. An empty list can easily
            // be misread by a caller as a decision to skip all tests.
            println!(
                "{}",
                json!({
                    "scope": if self.packages.is_some() {"packages"} else {"workspace"},
                    "changed_packages": self.packages.as_ref().map(|p| &p.changed),
                    "selected_packages": self.packages.as_ref().map(|p| &p.selected),
                    "command":command,
                    "change_source":self.source,
                    "reason":self.reason
                })
            );
        } else {
            println!("rba: {}\ncargo {}", self.reason, self.args.join(" "));
        }
    }
}

pub fn select(options: &[&str], execute: bool) -> Result<Plan> {
    let mut base = None;
    let mut changes = None;
    let mut json = false;
    let mut iter = options.iter();
    while let Some(&arg) = iter.next() {
        match arg {
            "--changes-json" if !execute && changes.is_none() && base.is_none() => {
                changes = Some(*iter.next().ok_or("expected a JSON file or -")?);
            }
            "--base" if base.is_none() && changes.is_none() => {
                let revision = *iter.next().ok_or("missing base revision")?;
                if revision.trim().is_empty() || revision.starts_with('-') {
                    return Err("expected a Git revision after --base".into());
                }
                base = Some(revision);
            }
            "--json" if !execute && !json => json = true,
            _ => return Err(format!("unexpected option: {arg}").into()),
        }
    }
    let mut layout = None;
    let selection = match changes {
        Some(path) => explicit(path, &mut layout),
        None => affected(base, &mut layout),
    };
    let (packages, reason) = match selection {
        Ok((packages, reason)) => (Some(packages), reason),
        Err(err) => (None, format!("workspace fallback ({err})")),
    };
    let mut args = vec!["test".to_string()];
    if let Some(packages) = &packages {
        for name in &packages.selected {
            args.extend(["-p".to_string(), name.clone()]);
        }
    } else {
        args.push("--workspace".to_string());
    }
    Ok(Plan {
        packages,
        args,
        reason,
        source: if changes.is_some() { "explicit" } else { "git" },
        json,
        layout,
    })
}

fn explicit(path: &str, layout: &mut Option<Layout>) -> Result<(Packages, String)> {
    const LIMIT: u64 = 1024 * 1024;
    let reader: Box<dyn Read> = if path == "-" {
        Box::new(std::io::stdin())
    } else {
        Box::new(std::fs::File::open(path)?)
    };
    let mut buf = Vec::new();
    reader.take(LIMIT + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > LIMIT {
        return Err("change list exceeds 1 MiB".into());
    }
    let paths: Vec<String> = serde_json::from_slice(&buf)?;
    if paths.len() > 16384
        || paths.iter().any(|s| {
            s.is_empty()
                || s.contains(['\0', '\\'])
                || s.split('/').any(|p| matches!(p, "" | "." | ".."))
                || !Path::new(s)
                    .components()
                    .all(|c| matches!(c, Component::Normal(_)))
        })
    {
        return Err("invalid workspace-relative change list".into());
    }
    classify(
        None,
        "explicit changes",
        paths.iter().map(String::as_str),
        layout,
    )
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git").args(args).current_dir(root).output()?;
    if !out.status.success() {
        return Err("Git baseline or change list unavailable".into());
    }
    Ok(String::from_utf8(out.stdout)?)
}

fn affected(base: Option<&str>, layout: &mut Option<Layout>) -> Result<(Packages, String)> {
    let git_root = git(Path::new("."), &["rev-parse", "--show-toplevel"])?;
    let root = Path::new(git_root.trim_end());
    let point = if let Some(rev) = base {
        let commit = git(
            root,
            &[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{rev}^{{commit}}"),
            ],
        )?;
        git(root, &["merge-base", "HEAD", commit.trim()])?
            .trim()
            .to_owned()
    } else {
        "HEAD".to_string()
    };
    let diff = git(
        root,
        &["diff", "--name-only", "--no-renames", "-z", &point, "--"],
    )?;
    let extra = git(root, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    // No dependency resolution for a clean tree or a known workspace-wide input.
    let paths = diff
        .split_terminator('\0')
        .chain(extra.split_terminator('\0'));
    classify(Some(root), &point, paths, layout)
}

fn classify<'a>(
    git_root: Option<&Path>,
    point: &str,
    paths: impl Iterator<Item = &'a str> + Clone,
    layout: &mut Option<Layout>,
) -> Result<(Packages, String)> {
    if paths.clone().next().is_none() {
        return Err("no changes against baseline".into());
    }
    if let Some(path) = paths.clone().find(|path| !path.ends_with(".rs")) {
        return Err(format!("shared or unclassified input {path:?}").into());
    }
    // Root-relative changes are only a hint, Cargo verifies membership.
    let try_single = paths
        .clone()
        .all(|p| p.starts_with("src/") || p.starts_with("tests/"))
        && git_root
            .unwrap_or(Path::new("."))
            .join("Cargo.lock")
            .is_file();
    let meta = crate::metadata::for_plan(try_single)?;
    let info = Layout::from_metadata(&meta)?;
    let root = info.root.clone();
    *layout = Some(info);
    if git_root.is_some_and(|dir| dir != root) {
        return Err("workspace is not the Git root".into());
    }

    let members = meta["workspace_members"]
        .as_array()
        .ok_or("no workspace members")?
        .iter()
        .filter_map(Value::as_str)
        .collect::<HashSet<_>>();
    let mut packages = HashMap::new();
    let mut by_dir = HashMap::new();
    for pkg in meta["packages"].as_array().ok_or("no packages")? {
        let id = pkg["id"].as_str().ok_or("missing package ID")?;
        if members.contains(id) {
            let dir = Path::new(
                pkg["manifest_path"]
                    .as_str()
                    .ok_or("missing package path")?,
            )
            .parent()
            .ok_or("missing package directory")?;
            packages.insert(id, pkg["name"].as_str().ok_or("missing package name")?);
            by_dir.insert(dir, pkg);
        }
    }
    if packages.len() != members.len() {
        return Err("incomplete package metadata".into());
    }
    // A target can point into another package via ../ or a symlink.
    // Mapping changes by their nearest manifest would miss the actual owner.
    for (dir, pkg) in &by_dir {
        for target in pkg["targets"].as_array().ok_or("missing Cargo targets")? {
            let src = Path::new(target["src_path"].as_str().ok_or("missing target path")?);
            let actual = src
                .canonicalize()
                .map_err(|_| "target path cannot be verified")?;
            if actual != src || actual.ancestors().find(|p| by_dir.contains_key(p)) != Some(*dir) {
                return Err("non-local or ambiguous Cargo target path".into());
            }
        }
    }
    let mut changed = HashSet::new();
    for path in paths {
        let file = root.join(path);
        if git_root.is_none() {
            let mut prefix = root.clone();
            for part in Path::new(path).components() {
                prefix.push(part);
                match prefix.symlink_metadata() {
                    Ok(m) if m.is_symlink() => return Err("symlink in explicit change path".into()),
                    Ok(_) => (),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                    Err(e) => return Err(e.into()),
                }
            }
        }
        let Some((dir, pkg)) = file.ancestors().find_map(|p| by_dir.get_key_value(p)) else {
            return Err(format!("unmapped input {path:?}").into());
        };
        let relative = file.strip_prefix(dir)?;
        if file.extension().is_none_or(|ext| ext != "rs")
            || !(relative.starts_with("src") || relative.starts_with("tests"))
            || pkg["targets"].as_array().is_none_or(|targets| {
                targets.iter().any(|t| {
                    t["kind"][0] == "custom-build"
                        && t["src_path"].as_str().is_some_and(|p| Path::new(p) == file)
                })
            })
        {
            return Err(format!("shared or unclassified input {path:?}").into());
        }
        // A test target can also be a module of another binary. Cargo's
        // target list alone cannot prove that running just one is sufficient.
        changed.insert(pkg["id"].as_str().ok_or("missing package ID")?);
    }
    let names = |ids: &HashSet<&str>| -> BTreeSet<String> {
        ids.iter()
            .filter_map(|id| packages.get(id).map(|name| name.to_string()))
            .collect()
    };
    let direct = names(&changed);
    if members.len() == 1
        && let Some(package) = direct.first()
    {
        let reason = format!("vs {point}, changed {package} (single workspace member)");
        return Ok((
            Packages {
                selected: direct.clone(),
                changed: direct,
            },
            reason,
        ));
    }

    // Build reverse edges once. Each reachable consumer enters the queue once,
    // including consumers reached through a non-member path dependency.
    let mut reverse = HashMap::<&str, Vec<&str>>::new();
    let mut nodes = HashMap::new();
    let mut remaining = members;
    for node in meta["resolve"]["nodes"]
        .as_array()
        .ok_or("no dependency graph")?
    {
        let id = node["id"].as_str().ok_or("missing node ID")?;
        remaining.remove(id);
        nodes.insert(id, node);
        for dep in node["dependencies"]
            .as_array()
            .ok_or("incomplete dependencies")?
        {
            reverse
                .entry(dep.as_str().ok_or("missing dependency ID")?)
                .or_default()
                .push(id);
        }
    }
    if !remaining.is_empty() {
        return Err("incomplete dependency graph".into());
    }
    let mut queue: Vec<_> = changed.iter().copied().collect();
    while let Some(id) = queue.pop() {
        if let Some(users) = reverse.get(id) {
            for &user in users {
                if changed.insert(user) {
                    queue.push(user);
                }
            }
        }
    }
    // Selecting fewer roots can change Cargo's unified features. If an
    // enabled dependency is reachable from both sides, do not assume that
    // the narrower command will still exercise the same feature set.
    let reach = |selected: bool| -> Result<HashSet<&str>> {
        let mut stack = packages
            .keys()
            .copied()
            .filter(|id| changed.contains(id) == selected)
            .collect::<Vec<_>>();
        let mut seen = HashSet::new();
        while let Some(id) = stack.pop() {
            if seen.insert(id) {
                let node = nodes.get(id).ok_or("incomplete dependency graph")?;
                for dep in node["dependencies"]
                    .as_array()
                    .ok_or("missing dependencies")?
                {
                    stack.push(dep.as_str().ok_or("missing dependency ID")?);
                }
            }
        }
        Ok(seen)
    };
    if packages.keys().any(|id| !changed.contains(id)) {
        let chosen = reach(true)?;
        let omitted = reach(false)?;
        if chosen
            .intersection(&omitted)
            .any(|id| nodes[id]["features"].as_bool() != Some(false))
        {
            return Err("shared dependency features may change with package selection".into());
        }
    }
    let selected = names(&changed);
    if selected.is_empty() {
        return Err("no package selected".into());
    }
    let reason = format!(
        "vs {point}, changed {} + transitive consumers (default features)",
        direct
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok((
        Packages {
            changed: direct,
            selected,
        },
        reason,
    ))
}
