//! Only cache a previous Cargo decision for the standard target/build layout.
//! Only real manifests above the current directory can supply the workspace
//! root. Cached dependency paths are used only for filesystem metadata checks.
use crate::{Result, metadata};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    hash::{DefaultHasher, Hash, Hasher},
    io,
    path::{Path, PathBuf},
};

pub struct Layout {
    pub root: PathBuf,
    pub standard: bool,
    local: BTreeSet<PathBuf>,
    pending: BTreeSet<PathBuf>,
    // Reuse cold --no-deps queries during sharing validation. Never persist
    // full metadata or use the test planner's differently filtered graph here.
    pub queried: BTreeMap<PathBuf, Value>,
}

impl Layout {
    pub fn query() -> Result<Self> {
        let meta = metadata::layout()?;
        let mut layout = Self::from_metadata(&meta)?;
        if layout.local.is_empty() {
            layout.queried.insert(layout.root.clone(), meta);
        }
        Ok(layout)
    }

    pub fn from_metadata(meta: &Value) -> Result<Self> {
        let root = PathBuf::from(meta["workspace_root"].as_str().ok_or("unknown workspace")?);
        let target = root.join("target");
        let standard = meta["target_directory"].as_str().map(Path::new) == Some(&target)
            && meta["build_directory"] == meta["target_directory"];
        let mut layout = Self {
            root,
            standard,
            local: BTreeSet::new(),
            pending: BTreeSet::new(),
            queried: BTreeMap::new(),
        };
        for pkg in meta["packages"].as_array().ok_or("missing packages")? {
            if pkg["source"].is_null() {
                layout.add_package(pkg)?;
            }
        }
        Ok(layout)
    }

    fn add_package(&mut self, pkg: &Value) -> Result<()> {
        let manifest = Path::new(
            pkg["manifest_path"]
                .as_str()
                .ok_or("missing package path")?,
        );
        let dir = manifest.parent().ok_or("missing package directory")?;
        if dir != self.root {
            self.local.insert(dir.to_owned());
        }
        for dep in pkg["dependencies"]
            .as_array()
            .ok_or("missing dependencies")?
        {
            if let Some(path) = dep["path"].as_str() {
                self.pending.insert(PathBuf::from(path));
            }
        }
        Ok(())
    }

    // --no-deps already covers all workspace members. Only query external
    // path packages not included in the initial metadata, once per cold probe.
    pub fn complete(&mut self) -> Result<()> {
        while let Some(dir) = self.pending.pop_first() {
            if dir == self.root || self.local.contains(&dir) {
                continue;
            }
            let manifest = dir.join("Cargo.toml");
            let meta = metadata::local_package(&manifest)?;
            let pkg = meta["packages"]
                .as_array()
                .and_then(|pkgs| {
                    pkgs.iter()
                        .find(|pkg| pkg["manifest_path"].as_str().map(Path::new) == Some(&manifest))
                })
                .ok_or("unknown local package")?;
            self.add_package(pkg)?;
            if meta["packages"].as_array().is_some_and(|p| p.len() == 1) {
                self.queried.insert(dir, meta);
            }
        }
        Ok(())
    }

    pub fn covers(&self, plan: &Self) -> bool {
        self.root == plan.root
            && plan.standard
            && plan.local.is_subset(&self.local)
            && plan
                .pending
                .iter()
                .all(|d| d == &self.root || self.local.contains(d))
    }

    pub fn owner(&self) -> Result<String> {
        private_owner(&self.root, &self.local)
    }
}

pub fn key(workspace: &str) -> String {
    let mut hash = DefaultHasher::new();
    workspace.hash(&mut hash);
    format!("{:016x}", hash.finish())
}

// A directory's mtime/ctime changes with normal edits (including creation
// of target/). Prefer stable filesystem identity, plus birth time where
// supported to distinguish reused inode numbers.
pub fn instance(dir: &Path) -> io::Result<String> {
    let meta = dir.metadata()?;
    if !meta.is_dir() {
        return Err(io::Error::other("expected project directory"));
    }
    let mut hash = DefaultHasher::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino(), meta.created().ok()).hash(&mut hash);
    }
    #[cfg(not(unix))]
    meta.created()?.hash(&mut hash);
    Ok(format!("{:016x}", hash.finish()))
}

pub fn private_owner(root: &Path, local: &BTreeSet<PathBuf>) -> Result<String> {
    let path = root.to_str().ok_or("invalid workspace path")?;
    let mut hash = DefaultHasher::new();
    instance(root)?.hash(&mut hash);
    for dir in local {
        dir.hash(&mut hash);
        instance(dir)?.hash(&mut hash);
    }
    Ok(format!("private:{:016x}:{path}", hash.finish()))
}

pub const CLIPPY: &str = "clippy:";
pub const WRAPPED: &str = "wrapped:";

// A temporary wrapper must not create the normal private/build directory:
// that would opt the project out of sharing even after the wrapper is gone.
// Store only a fingerprint, never the contents of environment variables.
pub fn wrapped_owner(identity: &str) -> Option<String> {
    let mut hash = DefaultHasher::new();
    let mut found = false;
    for name in [
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "CARGO_BUILD_RUSTC_WRAPPER",
        "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
    ] {
        if let Some(value) = env::var_os(name) {
            found = true;
            (name, value).hash(&mut hash);
        }
    }
    if !found {
        return None;
    }
    identity.hash(&mut hash);
    Some(format!(
        "{WRAPPED}{:016x}:{}",
        hash.finish(),
        workspace(identity)?
    ))
}

// Cargo-clippy supplies its own workspace wrapper. Its checks cannot rely
// on our pass-through wrapper's path to distinguish same-name projects.
pub fn clippy_owner(workspace: &str) -> String {
    format!("{CLIPPY}{workspace}")
}

// Legacy path-only owners remain readable by GC, never by the build route.
pub fn workspace(owner: &str) -> Option<&str> {
    let owner = owner.strip_prefix(CLIPPY).unwrap_or(owner);
    if let Some(value) = owner
        .strip_prefix("private:")
        .or_else(|| owner.strip_prefix(WRAPPED))
    {
        let (id, path) = value.split_once(':')?;
        if id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(path);
        }
        return None;
    }
    Some(owner)
}

pub struct Probe {
    // A verified layout can be reused more broadly than it is safe to
    // set concurrency defaults or share compilation with another workspace.
    pub configured: bool,
    roots: Vec<PathBuf>,
    filename: String,
    signature: String,
}

// Small, self-contained configs are common even in workspaces with the
// default build directories (aliases, target flags, job counts). Hash their
// contents, never the resolved environment. Includes can pull in additional
// files, and escaped keys can hide includes. In doubt, ask Cargo each time.
fn config_signature(dir: &Path, state: &mut DefaultHasher) -> Option<bool> {
    let mut configured = false;
    for file in ["config", "config.toml"] {
        let path = dir.join(file);
        match path.symlink_metadata() {
            Ok(meta) if meta.is_file() && meta.len() <= 64 * 1024 => {
                let text = fs::read_to_string(&path).ok()?;
                if ["include", "\\", "target-dir", "build-dir"]
                    .iter()
                    .any(|s| text.contains(s))
                {
                    return None;
                }
                path.hash(state);
                text.hash(state);
                configured = true;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            _ => return None,
        }
    }
    Some(configured)
}

impl Probe {
    pub fn new() -> Option<Self> {
        let home = env::var_os("CARGO_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".cargo")))?;
        let mut state = DefaultHasher::new();
        let mut configured = config_signature(&home, &mut state)?;
        let mut roots = Vec::new();
        for var in ["RUSTUP_TOOLCHAIN", "RUSTUP_HOME", "CARGO_HOME", "PATH"] {
            env::var_os(var).hash(&mut state);
        }
        let cwd = env::current_dir().ok()?;
        for dir in cwd.ancestors() {
            configured |= config_signature(&dir.join(".cargo"), &mut state)?;
            for name in ["Cargo.toml", "rust-toolchain.toml", "rust-toolchain"] {
                let path = dir.join(name);
                match path.symlink_metadata() {
                    Ok(meta) if meta.is_file() => {
                        path.hash(&mut state);
                        meta.len().hash(&mut state);
                        meta.modified().ok()?.hash(&mut state);
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::MetadataExt;
                            (meta.ino(), meta.ctime(), meta.ctime_nsec()).hash(&mut state);
                        }
                        if name == "Cargo.toml" {
                            roots.push(dir.to_owned());
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    _ => return None,
                }
            }
        }
        let filename = format!("layout-{}", key(roots.first()?.to_str()?));
        Some(Self {
            configured,
            roots,
            filename,
            signature: format!("{:016x}", state.finish()),
        })
    }

    // Invalidate the local graph if any member or external manifest changed.
    // Replacing a directory changes the owner even for identical manifests.
    fn graph_signature(&self, root: &Path, local: &BTreeSet<PathBuf>) -> Option<String> {
        let mut hash = DefaultHasher::new();
        self.signature.hash(&mut hash);
        root.hash(&mut hash);
        for dir in local {
            if !dir.is_absolute() {
                return None;
            }
            let meta = dir.join("Cargo.toml").symlink_metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            dir.hash(&mut hash);
            meta.len().hash(&mut hash);
            meta.modified().ok()?.hash(&mut hash);
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()).hash(&mut hash);
            }
        }
        Some(format!("{:016x}", hash.finish()))
    }

    pub fn lookup(&self, base: &Path) -> Option<Layout> {
        let path = base.join(&self.filename);
        let info = path.symlink_metadata().ok()?;
        if !info.is_file() || info.len() > 1024 * 1024 {
            return None;
        }
        let (root, signature, local): (PathBuf, String, BTreeSet<PathBuf>) =
            serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        if !self.roots.contains(&root) || self.graph_signature(&root, &local)? != signature {
            return None;
        }
        Some(Layout {
            root,
            standard: true,
            local,
            pending: BTreeSet::new(),
            queried: BTreeMap::new(),
        })
    }

    pub fn remember(&self, base: &Path, layout: &Layout) {
        if self.roots.contains(&layout.root)
            && let Some(sig) = self.graph_signature(&layout.root, &layout.local)
            && let Ok(data) = serde_json::to_vec(&(&layout.root, sig, &layout.local))
        {
            self.write(base, &self.filename, &data);
        }
    }

    pub fn matches_signature(&self, path: &Path) -> bool {
        path.symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() == 16)
            && fs::read(path).is_ok_and(|data| data == self.signature.as_bytes())
    }

    pub fn write_signature(&self, slot: &Path, name: &str) {
        self.write(slot, name, self.signature.as_bytes());
    }

    fn write(&self, slot: &Path, name: &str, data: &[u8]) {
        // A lost race only costs an extra metadata query on the next call.
        let path = slot.join(name);
        let temp = slot.join(format!(".layout-{}.tmp", std::process::id()));
        let Ok(mut file) = fs::File::create_new(&temp) else {
            return;
        };
        use std::io::Write;
        if file
            .write_all(data)
            .and_then(|()| fs::rename(&temp, path))
            .is_err()
        {
            let _ = fs::remove_file(temp);
        }
    }
}
