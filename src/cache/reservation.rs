//! Cooperative admission for explicit guards. No shared counter to repair on
//! crash. Each live reservation is a locked file, serialized by a directory lock.
use super::{MIB, observe::Volume, real_dir, space};
use crate::Result;
use std::{
    env,
    fs::{self, File, TryLockError},
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

const PARENT: &str = "RBA_GUARD_TOKEN";
type Claims = Vec<(u64, u64, u64)>; // device, incremental peak, free-space floor

pub(super) struct Lease {
    file: File,
    path: PathBuf,
}

impl Drop for Lease {
    fn drop(&mut self) {
        // The foreground command has finished. Do not let a background daemon
        // inheriting the descriptor hold this reservation indefinitely.
        if let Some(dir) = self.path.parent()
            && let Ok(gate) = File::open(dir)
            && gate.try_lock().is_ok()
        {
            let _ = fs::remove_file(&self.path);
        }
        let _ = self.file.unlock();
    }
}

fn fits(free: u64, peak: u64, floor: u64, active: &[(u64, u64)]) -> bool {
    // Never credit a reduction in free space to any particular job.
    let mut required = Some(peak);
    let mut reserve = floor;
    for &(amount, min) in active {
        required = required.and_then(|n| n.checked_add(amount));
        reserve = reserve.max(min);
    }
    required
        .and_then(|n| n.checked_add(reserve))
        .is_some_and(|n| n <= free)
}

fn active(dir: &Path) -> Result<Vec<(String, Claims)>> {
    let mut jobs = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(token) = name
            .to_str()
            .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        else {
            continue;
        };
        if !entry.file_type()?.is_file() {
            return Err("invalid reservation file".into());
        }
        let file = File::open(entry.path())?;
        match file.try_lock() {
            Ok(()) => fs::remove_file(entry.path())?, // exited or interrupted before spawn
            Err(TryLockError::WouldBlock) => {
                let data = serde_json::from_reader(file.take(16384))?;
                jobs.push((token.to_owned(), data));
            }
            Err(TryLockError::Error(err)) => return Err(err.into()),
        }
    }
    Ok(jobs)
}

fn register(dir: &Path, claims: Claims, cmd: &mut Command) -> Result<Lease> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| "cannot generate guard token")?;
    let token = format!("{:032x}", u128::from_le_bytes(bytes));
    let path = dir.join(&token);
    let mut file = File::create_new(&path)?;
    file.lock()?;
    file.write_all(&serde_json::to_vec(&claims)?)?;
    cmd.env(PARENT, token);
    // Keep the lock alive if the wrapper is killed during this command. Clear
    // CLOEXEC only in the forked child. fcntl is async-signal-safe.
    let fd = file.as_raw_fd();
    unsafe {
        cmd.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(Lease { file, path })
}

pub(super) fn acquire(
    base: &Path,
    volumes: &[Volume],
    peak: u64,
    wait: Duration,
    cmd: &mut Command,
) -> Result<Option<Lease>> {
    let dir = base.join("reservations");
    fs::create_dir_all(base)?;
    if !real_dir(base) {
        return Err("invalid cache root".into());
    }
    fs::create_dir_all(&dir)?;
    if !real_dir(&dir) {
        return Err("invalid reservations directory".into());
    }
    let claims = volumes
        .iter()
        .map(|v| {
            let id = v
                .device
                .ok_or_else(|| format!("unknown filesystem for {:?}", v.path))?;
            Ok((id, peak, v.floor))
        })
        .collect::<Result<Claims>>()?;
    let start = Instant::now();
    let parent = env::var(PARENT).ok();
    loop {
        let gate = File::open(&dir)?;
        let mut blocked = None;
        match gate.try_lock() {
            Ok(()) => {
                let jobs = active(&dir)?;
                if let Some((_, outer)) =
                    jobs.iter().find(|(name, _)| Some(name) == parent.as_ref())
                {
                    if !claims
                        .iter()
                        .all(|(id, p, f)| outer.iter().any(|(d, a, r)| id == d && p <= a && f <= r))
                    {
                        return Err("nested guard exceeds outer reservation. Declare all paths and budgets on the outer command".into());
                    }
                    return Ok(None);
                }
                for (volume, &(id, _, floor)) in volumes.iter().zip(&claims) {
                    if space::device(&volume.path) != Some(id) {
                        return Err(format!("filesystem changed for {:?}", volume.path).into());
                    }
                    let stats = space::stats(&volume.path)?;
                    if stats.total_space() == 0 {
                        return Err(format!("unknown capacity for {:?}", volume.path).into());
                    }
                    let free = stats.available_space();
                    let others = jobs
                        .iter()
                        .flat_map(|(_, records)| records)
                        .filter(|(dev, _, _)| *dev == id)
                        .map(|(_, p, r)| (*p, *r))
                        .collect::<Vec<_>>();
                    if !fits(free, peak, floor, &others) {
                        blocked = Some(format!(
                            "insufficient space at {:?} ({} MiB free, {} MiB peak, {} MiB minimum, {} other reservations)",
                            volume.path,
                            free / MIB,
                            peak / MIB,
                            floor / MIB,
                            others.len()
                        ));
                        break;
                    }
                }
                if blocked.is_none() {
                    return Ok(Some(register(&dir, claims, cmd)?));
                }
            }
            Err(TryLockError::WouldBlock) => {
                // A simultaneous registration says nothing about available
                // disk space. Bound lock contention separately from the
                // optional wait for another build to finish.
                let deadline = wait.max(Duration::from_millis(150));
                if start.elapsed() >= deadline {
                    return Err("guard registration is busy".into());
                }
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            Err(TryLockError::Error(err)) => return Err(err.into()),
        }
        drop(gate);
        let left = wait.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Err(format!("guard refused to start: {}", blocked.unwrap()).into());
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_peaks_keep_the_strongest_floor_and_never_overflow() {
        let gib = super::super::GIB;
        let (free, peak, floor) = (10 * gib, 5 * gib, 2 * gib);
        assert!(fits(free, peak, floor, &[]));
        assert!(!fits(free, peak, 0, &[(peak, floor)]));
        assert!(fits(free, 3 * gib, floor, &[(peak, floor)]));
        assert!(!fits(u64::MAX, u64::MAX, 1, &[]));
    }
}
