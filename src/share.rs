//! One optional trusted tree. Cargo chooses which dependency artifacts are
//! fresh. Workspace outputs need their own hash even for identical crate names.
use crate::{
    Result,
    layout::{self, Layout, Probe, key},
    metadata,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

const SETTING: &str = "share-root";
const VALIDATED: &str = "registry-only-v1";
pub const PREFIX: &str = "shared:";

pub(crate) fn configured(base: &Path) -> Result<Option<PathBuf>> {
    let path = base.join(SETTING);
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Ok(m) if m.is_file() && m.len() <= 8192 => (),
        _ => return Err("invalid share-root file".into()),
    }
    let root = PathBuf::from(fs::read_to_string(path)?);
    if !root.is_absolute() || root.parent().is_none() {
        return Err("invalid trusted parent".into());
    }
    Ok(Some(root))
}

pub fn configure(base: &Path, args: &[&str]) -> Result<()> {
    let path = base.join(SETTING);
    match args {
        [] => (),
        ["--off"] => match fs::remove_file(&path) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        },
        ["--root", value] => {
            if !cfg!(unix) || !Path::new("/usr/bin/env").is_file() {
                return Err("sharing requires Unix with /usr/bin/env".into());
            }
            let root = fs::canonicalize(value)?;
            let name = root.to_str().ok_or("expected a UTF-8 directory")?;
            if !root.is_dir()
                || root.parent().is_none()
                || name.len() > 8192
                || env::var_os("HOME")
                    .and_then(|p| fs::canonicalize(p).ok())
                    .as_ref()
                    == Some(&root)
            {
                return Err("choose a dedicated directory containing only trusted projects".into());
            }
            fs::create_dir_all(base)?;
            if !base.symlink_metadata()?.is_dir() {
                return Err("invalid cache directory".into());
            }
            let tmp = base.join(format!(".share-root-{}", std::process::id()));
            let mut out = fs::File::create_new(&tmp)?;
            if let Err(e) = out
                .write_all(name.as_bytes())
                .and_then(|_| fs::rename(&tmp, &path))
            {
                let _ = fs::remove_file(tmp);
                return Err(e.into());
            }
        }
        _ => return Err("usage: rba share [--root DIR | --off]".into()),
    }
    match configured(base)? {
        Some(root) => println!(
            "Shared builds for eligible new projects under {root:?}. Only use trusted projects here."
        ),
        None => println!("Cross-project sharing off. Existing caches retained."),
    }
    Ok(())
}

// Cache only each manifest's declared edges. Revisit every reachable local
// manifest on each build, so changing a transitive path invalidates the route.
type Edges = (String, Vec<PathBuf>);

fn edges(dir: &Path, slot: &Path, refresh: Option<&Layout>, persist: bool) -> Result<Edges> {
    let manifest = dir.join("Cargo.toml");
    let info = manifest.symlink_metadata()?;
    if !info.is_file() || info.len() > 256 * 1024 {
        return Err("unsupported manifest".into());
    }
    let text = fs::read_to_string(&manifest)?;
    // --no-deps omits source overrides. Decline their spelling even in
    // comments, escaped keys, and workspace membership globs.
    if ["patch", "replace", "members", "\\"]
        .iter()
        .any(|word| text.contains(word))
    {
        return Err("possible source or workspace override".into());
    }
    let name = manifest.to_str().ok_or("non-UTF8 manifest")?;
    let cache = slot.join(format!("edges-{}", key(name)));
    let signature = key(&text);
    if cache
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() < 65536)
        && let Ok(data) = fs::read(&cache)
        && let Ok((path, previous, edges)) =
            serde_json::from_slice::<(String, String, Edges)>(&data)
        && path == name
        && previous == signature
    {
        return Ok(edges);
    }
    let layout = refresh.ok_or("dependency information needs refresh")?;
    let fetched;
    let meta = if let Some(info) = layout.queried.get(dir) {
        info
    } else {
        fetched = metadata::local_package(&manifest)?;
        &fetched
    };
    let Some([pkg]) = meta["packages"].as_array().map(Vec::as_slice) else {
        return Err("multi-package workspace".into());
    };
    if pkg["manifest_path"].as_str() != Some(name)
        || meta["workspace_root"].as_str().map(Path::new) != Some(dir)
    {
        return Err("external workspace root".into());
    }
    let package = pkg["name"].as_str().ok_or("unknown package name")?;
    let mut paths = Vec::new();
    for dep in pkg["dependencies"]
        .as_array()
        .ok_or("unknown dependencies")?
    {
        if let Some(path) = dep["path"].as_str() {
            paths.push(PathBuf::from(path));
        } else if !dep["source"]
            .as_str()
            .is_some_and(|s| s.starts_with("registry+") || s.starts_with("sparse+"))
        {
            return Err("unsupported dependency source".into());
        }
    }
    let edges = (package.to_owned(), paths);
    if !persist {
        return Ok(edges);
    }
    let bytes = serde_json::to_vec(&(name, signature, &edges))?;
    let tmp = slot.join(format!(".edges-{}", std::process::id()));
    if let Ok(mut file) = fs::File::create_new(&tmp)
        && file
            .write_all(&bytes)
            .and_then(|_| fs::rename(&tmp, &cache))
            .is_err()
    {
        let _ = fs::remove_file(tmp);
    }
    Ok(edges)
}

fn sources(
    root: &Path,
    parent: &Path,
    slot: &Path,
    refresh: Option<&Layout>,
    persist: bool,
) -> Result<BTreeMap<String, PathBuf>> {
    let mut bindings = BTreeMap::new();
    let mut queue = vec![root.to_path_buf()];
    let mut seen = BTreeSet::new();
    while let Some(dir) = queue.pop() {
        if !seen.insert(dir.clone()) {
            continue;
        }
        if !dir.starts_with(parent) || dir.canonicalize()? != dir {
            return Err("dependency outside trusted tree or noncanonical path".into());
        }
        let (name, deps) = edges(&dir, slot, refresh, persist)?;
        if dir != root && bindings.insert(name, dir).is_some() {
            return Err("conflicting local package names".into());
        }
        queue.extend(deps);
    }
    Ok(bindings)
}

pub struct Shared {
    pub owner: String,
    pub wrapper: PathBuf,
    bindings: BTreeMap<String, PathBuf>,
}

impl Shared {
    #[cfg(unix)]
    pub(crate) fn explicit(
        owner: String,
        wrapper: PathBuf,
        bindings: BTreeMap<String, PathBuf>,
    ) -> Self {
        Self {
            owner,
            wrapper,
            bindings,
        }
    }
    // Reserve each local crate name for one source tree. Appending immutable
    // bindings permits partial overlap without mixing unrelated same-name code.
    pub fn bind(&self, pool: &Path, persist: bool) -> Result<()> {
        for (name, dir) in &self.bindings {
            let file = pool.join(format!("source-{}", key(name)));
            let bytes = serde_json::to_vec(&(name, dir, layout::instance(dir)?))?;
            if let Err(e) = file.symlink_metadata()
                && e.kind() == io::ErrorKind::NotFound
            {
                if !persist {
                    continue;
                }
                // Publish a complete binding without replacing another
                // process's choice of source for the same crate.
                let tmp = pool.join(format!(".binding-{}", std::process::id()));
                let mut out = fs::File::create_new(&tmp)?;
                let result = out
                    .write_all(&bytes)
                    .and_then(|_| fs::hard_link(&tmp, &file));
                let _ = fs::remove_file(&tmp);
                if let Err(e) = result
                    && e.kind() != io::ErrorKind::AlreadyExists
                {
                    return Err(e.into());
                }
            }
            let info = file.symlink_metadata()?;
            if !info.is_file() || info.len() != bytes.len() as u64 || fs::read(file)? != bytes {
                return Err(format!("conflicting source for {name}").into());
            }
        }
        Ok(())
    }
}

pub enum Selection {
    Shared(Shared),
    Isolated { owner: String, reason: &'static str },
}

// The doctor checks the very same boundaries, without creating bindings,
// symlinks, cached manifests, or eligibility markers.
pub fn select(
    base: &Path,
    layout: &Layout,
    slot: &Path,
    probe: &Probe,
    workspace: &str,
    clippy: bool,
    persist: bool,
) -> Result<Selection> {
    let root = &layout.root;
    let parent = configured(base)?.ok_or("sharing disabled")?;
    if !root.starts_with(&parent) || !root.canonicalize()?.starts_with(&parent) {
        return Err("outside trusted root".into());
    }
    let bindings = if probe.matches_signature(&slot.join(VALIDATED)) {
        BTreeMap::new()
    } else {
        let bindings = sources(root, &parent, slot, Some(layout), persist)?;
        if persist && bindings.is_empty() {
            probe.write_signature(slot, VALIDATED);
        }
        bindings
    };
    // Only otherwise eligible projects need a separate command-specific
    // slot. Neither Clippy nor another wrapper may reserve names in the pool.
    let wrapped = layout::wrapped_owner(workspace);
    if clippy {
        return Ok(Selection::Isolated {
            owner: layout::clippy_owner(wrapped.as_deref().unwrap_or(workspace)),
            reason: "isolated Clippy workspace wrapper",
        });
    }
    if let Some(owner) = wrapped {
        return Ok(Selection::Isolated {
            owner,
            reason: "existing compiler wrapper",
        });
    }
    // Cargo hashes this path for workspace members only. The same pass-through
    // program has a distinct path in every validated private slot.
    // Keep the utility basename too. Some env implementations dispatch by
    // argv[0] and reject a symlink named "workspace-rustc".
    let runner = Path::new("/usr/bin/env");
    let wrapper = slot.join("env");
    #[cfg(unix)]
    if persist
        && wrapper
            .symlink_metadata()
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        && let Err(e) = std::os::unix::fs::symlink(runner, &wrapper)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e.into());
    }
    let absent = wrapper
        .symlink_metadata()
        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
    if !cfg!(unix)
        || !runner.is_file()
        || ((persist || !absent) && fs::read_link(&wrapper)? != runner)
    {
        return Err("unexpected workspace wrapper".into());
    }
    let owner = format!("{PREFIX}{}", parent.display());
    Ok(Selection::Shared(Shared {
        owner,
        wrapper,
        bindings,
    }))
}

// Only on explicit request. Inspect cached manifests; never execute commands
// in a consumer, or walk the user's source tree looking for projects.
pub fn consumers(base: &Path, args: &[&str]) -> Result<()> {
    let (dir, json) = match args {
        [] => (".", false),
        ["--json"] => (".", true),
        [dir] | [dir, "--json"] | ["--json", dir] if !dir.starts_with('-') => {
            (*dir, args.len() == 2)
        }
        _ => return Err("usage: rba consumers [DIR] [--json]".into()),
    };
    let parent = configured(base)?.ok_or("cross-project sharing is off")?;
    let dir = fs::canonicalize(dir)?;
    let library = dir
        .ancestors()
        .find(|p| p.join("Cargo.toml").is_file())
        .filter(|p| p.starts_with(&parent))
        .ok_or("expected a Cargo project in the trusted tree")?;
    let Observed {
        projects,
        mut unknown,
    } = observed(base, &parent)?;
    let consumers = projects
        .into_iter()
        .filter_map(|(root, deps)| {
            (Path::new(&root) != library && deps.contains(library)).then_some(root)
        })
        .collect::<BTreeSet<_>>();
    if let Some(path) = library.to_str() {
        unknown.remove(path);
    }
    if json {
        println!(
            "{}",
            serde_json::json!({"library":library,"consumers":consumers,"unverified":unknown,"scope":"observed"})
        );
    } else {
        println!("Observed projects using {library:?} (partial, no tests run):");
        for path in consumers {
            println!("  {path:?}  cargo test --workspace");
        }
        for path in unknown {
            println!("  {path:?}  unverified");
        }
    }
    Ok(())
}

pub struct Observed {
    pub projects: BTreeMap<String, BTreeSet<PathBuf>>,
    pub unknown: BTreeSet<String>,
}

pub fn observed(base: &Path, parent: &Path) -> Result<Observed> {
    let mut unknown = BTreeSet::new();
    let mut current = BTreeMap::new();
    for entry in fs::read_dir(base)? {
        let slot = entry?.path();
        let Ok((_, owner)) = crate::cache::open_owner(&slot) else {
            continue;
        };
        // Auxiliary slots are not additional observed projects.
        if owner.starts_with(layout::CLIPPY) || owner.starts_with(layout::WRAPPED) {
            continue;
        }
        let Some(path) = layout::workspace(&owner) else {
            continue;
        };
        let root = Path::new(path);
        if !root.starts_with(parent) || !root.is_dir() {
            continue;
        }
        match sources(root, parent, &slot, None, false) {
            Ok(deps) => {
                let dirs = deps.into_values().collect::<BTreeSet<_>>();
                if layout::private_owner(root, &dirs).ok().as_ref() == Some(&owner) {
                    current.insert(path.to_owned(), dirs);
                } else {
                    unknown.insert(path.to_owned());
                }
            }
            Err(_) => {
                unknown.insert(path.to_owned());
            }
        }
    }
    unknown.retain(|path| !current.contains_key(path));
    Ok(Observed {
        projects: current,
        unknown,
    })
}
