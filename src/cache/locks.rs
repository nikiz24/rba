//! Nonblocking checks for collection and on-demand diagnostics.
//! Ordinary builds acquire their RBA lease and leave Cargo locking to Cargo.
use super::{open_owner, real_dir};
use std::{
    fs::{self, File, TryLockError},
    io,
    path::Path,
};

pub(super) fn same_volume(parent: &Path, dir: &Path) -> io::Result<()> {
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir() {
        return Err(io::Error::other("not a real directory"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.dev() != parent.metadata()?.dev() {
            return Err(io::Error::other("mount boundary"));
        }
    }
    #[cfg(not(unix))]
    let _ = parent;
    Ok(())
}

// Killing the RBA process releases its lease, but Cargo may still be
// compiling. Probe both Cargo layouts without creating a lock or waiting.
// Never descend into dependency trees, compiler sessions or script output.
pub(super) fn cargo_locks(root: &Path) -> io::Result<Option<Vec<File>>> {
    let mut locks = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(parent) = dirs.pop() {
        for entry in fs::read_dir(&parent)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let dir = entry.path();
            same_volume(root, &dir)?;
            for name in [".cargo-build-lock", ".cargo-lock"] {
                let marker = dir.join(name);
                match marker.symlink_metadata() {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                    Ok(m) if !m.is_file() => return Ok(None),
                    Ok(_) => (),
                }
                let file = File::options().read(true).write(true).open(marker)?;
                match file.try_lock() {
                    Ok(()) => locks.push(file),
                    Err(TryLockError::WouldBlock) => return Ok(None),
                    Err(TryLockError::Error(e)) => return Err(e),
                }
            }
            if parent == root {
                dirs.push(dir);
            }
        }
    }
    Ok(Some(locks))
}

// Only called for a validated managed route from doctor. A missing build
// never needs to be created to inspect it. Errors mean unknown, not idle.
pub(super) fn busy(build: &Path) -> Option<bool> {
    let dir = build.parent()?;
    if !build.try_exists().ok()? {
        return Some(false);
    }
    if !real_dir(dir.parent()?) || !real_dir(dir) || !real_dir(build) {
        return None;
    }
    let (owner, _) = open_owner(dir).ok()?;
    match owner.try_lock() {
        Err(TryLockError::WouldBlock) => Some(true),
        Err(TryLockError::Error(_)) => None,
        Ok(()) => Some(cargo_locks(build).ok()?.is_none()),
    }
}
