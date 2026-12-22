//! The fingerprint selects a directory only. Cargo still validates all inputs.
//! A disk cache hit never supplies an executable path or changes PATH.
use super::*;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::unix::fs::MetadataExt;

pub(super) struct Partition {
    pub id: String,
    pub cached: bool,
    pub proxy: bool,
    pub opaque: bool,
    pub micros: u128,
    files: String,
    resolved: Option<(PathBuf, PathBuf)>,
}

fn executable(name: &str) -> Result<PathBuf> {
    let path = env::var_os("PATH").ok_or("tool_not_found")?;
    env::split_paths(&path)
        .map(|p| p.join(name))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
        })
        .ok_or_else(|| "tool_not_found".into())
}

fn output(path: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = Command::new(path)
        .args(args)
        .env("RUSTUP_AUTO_INSTALL", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    if !out.status.success() || out.stdout.is_empty() || out.stdout.len() > 16384 {
        return Err("toolchain_probe_failed".into());
    }
    Ok(out.stdout)
}

// Recognize only the full Homebrew launcher pair, under the same
// installation, both pointing to the very same native Rustup executable.
// Any other shell syntax, location or target stays opaque.
fn brew_proxy(real: &Path, manager: &Path, name: &str) -> Option<()> {
    let root = real.parent()?.parent()?;
    let prefix = root.parent()?.parent()?.parent()?;
    let path = root.to_str()?;
    if !root.parent()?.ends_with("Cellar/rustup")
        || !path
            .bytes()
            .all(|b| b"/._-+".contains(&b) || b.is_ascii_alphanumeric())
        || manager.canonicalize().ok()? != root.join("bin/rustup")
        || real != root.join("bin").join(name)
    {
        return None;
    }
    let native = root.join("libexec/bin/rustup");
    let settings = prefix.join("etc/rustup/settings.toml");
    for tool in [name, "rustup"] {
        let launcher = root.join("bin").join(tool);
        let target = root.join("libexec/bin").join(tool);
        let expected = format!(
            "#!/bin/bash\nRUSTUP_OVERRIDE_UNIX_FALLBACK_SETTINGS=\"{}\" exec \"{}\"  \"$@\"\n",
            settings.display(),
            target.display()
        );
        if launcher.metadata().ok()?.len() != expected.len() as u64
            || fs::read(launcher).ok()? != expected.as_bytes()
            || target.canonicalize().ok()? != native
        {
            return None;
        }
    }
    let mut magic = [0; 2];
    File::open(native).ok()?.read_exact(&mut magic).ok()?;
    (magic != *b"#!").then_some(())
}

// Rustup installs symlinks or hardlinks. Some package managers put a shell
// launcher in front of the proxies. Resolve them in the caller's directory,
// respecting overrides, rust-toolchain.toml and the active default.
fn selected(name: &str) -> Result<(PathBuf, bool, bool)> {
    let path = executable(name)?;
    let real = path.canonicalize()?;
    let m = real.metadata()?;
    let manager = path.with_file_name("rustup");
    let linked = manager
        .metadata()
        .is_ok_and(|r| (r.dev(), r.ino()) == (m.dev(), m.ino()));
    let mut prefix = [0; 2];
    File::open(&real)?.read_exact(&mut prefix)?;
    let script = prefix == *b"#!";
    if (linked && !script) || (script && brew_proxy(&real, &manager, name).is_some()) {
        let bytes = output(&manager, &["which", name])?;
        let resolved = PathBuf::from(std::str::from_utf8(&bytes)?.trim_end());
        if !resolved.is_absolute() || !resolved.is_file() {
            return Err("invalid_proxy_result".into());
        }
        return Ok((resolved.canonicalize()?, true, false));
    }
    Ok((real, false, script))
}

fn identity(path: &Path) -> Result<impl Hash> {
    let m = path.metadata()?;
    if !m.is_file() || m.mode() & 0o111 == 0 {
        return Err("invalid_tool".into());
    }
    Ok((
        m.dev(),
        m.ino(),
        m.len(),
        m.ctime(),
        m.ctime_nsec(),
        m.mtime(),
        m.mtime_nsec(),
    ))
}

struct Selection {
    files: String,
    proxy: bool,
    opaque: bool,
    resolved: Option<(PathBuf, PathBuf)>,
}

fn select() -> Result<Selection> {
    let mut hash = DefaultHasher::new();
    let (cargo, cm, cs) = selected("cargo")?;
    let (rustc, rm, rs) = selected("rustc")?;
    let (proxy, opaque) = (cm || rm, cs || rs);
    for path in [&cargo, &rustc] {
        path.hash(&mut hash);
        identity(path)?.hash(&mut hash);
    }
    // Resolve both on every invocation. Only bypass a standard matched pair
    // of rustup proxies. No executable path is loaded from the cache.
    let matched = cm == rm
        && !opaque
        && cargo.parent() == rustc.parent()
        && cargo.ends_with("bin/cargo")
        && rustc.ends_with("bin/rustc")
        && cargo
            .ancestors()
            .nth(3)
            .is_some_and(|p| p.ends_with("toolchains"));
    if opaque {
        // Arbitrary shell dispatchers don't have a reliable selection API.
        // Probe every time and never borrow a saved dependency graph.
        for name in ["PATH", "RUSTUP_TOOLCHAIN", "RUSTUP_HOME"] {
            env::var_os(name).hash(&mut hash);
        }
    }
    Ok(Selection {
        files: format!("{:016x}", hash.finish()),
        proxy,
        opaque,
        resolved: matched.then_some((cargo, rustc)),
    })
}

pub(in crate::cache) fn token(path: &Path) -> Option<String> {
    let m = path.symlink_metadata().ok()?;
    if !m.is_file() || m.len() != 16 {
        return None;
    }
    let s = fs::read_to_string(path).ok()?;
    (s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit())).then_some(s)
}

fn publish(path: &Path, value: &str) -> io::Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let mut f = File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = f
        .write_all(value.as_bytes())
        .and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

impl Partition {
    pub fn detect(base: &Path, opts: &Options) -> Result<Self> {
        let start = Instant::now();
        let Selection {
            files,
            proxy,
            opaque,
            resolved,
        } = select()?;
        let record = base.join(format!("check-version-v1-{files}"));
        let prior = (!opaque).then(|| token(&record)).flatten();
        let cached = prior.is_some();
        let version = if let Some(id) = prior {
            id
        } else {
            let mut h = DefaultHasher::new();
            for (name, arg) in [("rustc", "-vV"), ("cargo", "-Vv")] {
                output(Path::new(name), &[arg])?.hash(&mut h);
            }
            let id = format!("{:016x}", h.finish());
            if !opaque {
                if select()?.files != files {
                    return Err("toolchain_changed".into());
                }
                let _ = publish(&record, &id);
            }
            id
        };
        let id = key(&format!(
            "pool-v1:{files}:{version}:{:?}:{:?}:{}",
            opts.target, opts.label, opts.incremental
        ));
        Ok(Self {
            id,
            resolved,
            files,
            cached,
            proxy,
            opaque,
            micros: start.elapsed().as_micros(),
        })
    }
    pub fn cargo(&self) -> Command {
        // Cargo keys its rustc probe cache on the launcher and rustup context.
        // Use the same pair as a direct invocation. Preserve PATH for scripts.
        if let Some((cargo, rustc)) = &self.resolved {
            let mut cmd = Command::new(cargo);
            cmd.env("RUSTC", rustc);
            cmd
        } else {
            Command::new("cargo")
        }
    }
    pub fn revalidate(&self) -> Result<()> {
        if select()?.files != self.files {
            return Err("toolchain_changed".into());
        }
        Ok(())
    }
    pub fn mark(&self, dir: &Path) -> Result<()> {
        let marker = dir.join("toolchain-v1");
        if token(&marker).as_ref() != Some(&self.id) {
            publish(&marker, &self.id)?;
        }
        Ok(())
    }
}
