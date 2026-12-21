//! Cooperative admission for explicit guards. No shared counter to repair on
//! crash. Each live reservation is a locked file, serialized by a directory lock.
use super::{MIB, observe::Volume, real_dir, space};
use crate::Result;
use serde_json::{Value, json};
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

type Jobs = Vec<(String, Claims)>;

struct Budget {
    other: u64,
    count: usize,
    floor: u64,
    required: u64,
}

fn budget(id: u64, peak: u64, mut floor: u64, jobs: &Jobs) -> Result<Budget> {
    let mut other = 0u64;
    let mut count = 0;
    for &(device, amount, min) in jobs.iter().flat_map(|(_, records)| records) {
        if id == device {
            other = other
                .checked_add(amount)
                .ok_or("reservation total overflow")?;
            floor = floor.max(min);
            count += 1;
        }
    }
    let required = peak
        .checked_add(other)
        .and_then(|n| n.checked_add(floor))
        .ok_or("reservation total overflow")?;
    Ok(Budget {
        other,
        count,
        floor,
        required,
    })
}

fn active(dir: &Path, cleanup: bool) -> Result<Jobs> {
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
            Ok(()) if cleanup => fs::remove_file(entry.path())?, // exited before spawn or stale
            Ok(()) => (),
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

struct Decision {
    claims: Claims,
    nested: bool,
    blocked: Option<String>,
    details: Vec<Value>,
}

// Preview and execution share the same calculation under the registration
// lock. Never attribute a change in free space to a particular running job.
fn decide(volumes: &[Volume], jobs: &Jobs, explain: bool) -> Result<Decision> {
    let parent = env::var(PARENT).ok();
    let outer = jobs.iter().find(|(name, _)| Some(name) == parent.as_ref());
    let mut result = Decision {
        claims: Vec::new(),
        nested: outer.is_some(),
        blocked: None,
        details: Vec::new(),
    };
    for volume in volumes {
        let id = volume
            .device
            .ok_or_else(|| format!("unknown filesystem for {:?}", volume.path))?;
        if space::device(&volume.path) != Some(id) {
            return Err(format!("filesystem changed for {:?}", volume.path).into());
        }
        let peak = volume.peak.ok_or("missing guard budget")?;
        let stats = space::stats(&volume.path)?;
        if stats.total_space() == 0 {
            return Err(format!("unknown capacity for {:?}", volume.path).into());
        }
        let free = stats.available_space();
        if let Some((_, claims)) = outer
            && !claims
                .iter()
                .any(|&(d, p, f)| id == d && peak <= p && volume.floor <= f)
        {
            return Err("nested guard exceeds outer reservation. Declare all paths and budgets on the outer command".into());
        }
        result.claims.push((id, peak, volume.floor));
        // A covered child may consume the allowance its caller already holds.
        let additional = if result.nested { 0 } else { peak };
        let b = budget(id, additional, volume.floor, jobs)?;
        let needed = if result.nested { b.floor } else { b.required };
        let deficit = needed.saturating_sub(free);
        if explain {
            result.details.push(json!({
                "path":volume.path.to_string_lossy(),"roles":volume.roles,
                "available_bytes":free,"peak_bytes":peak,"additional_peak_bytes":additional,
                "active_peak_bytes":b.other,"active_reservations":b.count,
                "min_free_bytes":b.floor,"required_bytes":needed,
                "shortfall_bytes":deficit,"can_start":deficit==0
            }));
        }
        if deficit > 0 && result.blocked.is_none() {
            result.blocked = Some(format!(
                "insufficient space at {:?} ({} MiB free, {} MiB peak, {} MiB minimum, {} active reservations, {} MiB short)",
                volume.path,
                free / MIB,
                peak / MIB,
                b.floor / MIB,
                b.count,
                deficit.div_ceil(MIB)
            ));
        }
    }
    Ok(result)
}

fn inspect(base: &Path, volumes: &[Volume]) -> Result<Decision> {
    let dir = base.join("reservations");
    for path in [base, dir.as_path()] {
        match path.symlink_metadata() {
            Ok(meta) if meta.is_dir() => (),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return decide(volumes, &Vec::new(), true);
            }
            _ => return Err("invalid reservation directory".into()),
        }
    }
    // No creation, stale record removal or waiting in a read-only probe.
    let gate = File::open(&dir)?;
    gate.try_lock()
        .map_err(|_| "guard registration unavailable")?;
    decide(volumes, &active(&dir, false)?, true)
}

pub(super) fn preview(
    base: &Path,
    volumes: &[Volume],
    json: bool,
    discovery: Option<Value>,
) -> Result<i32> {
    let d = match inspect(base, volumes) {
        Ok(d) => d,
        Err(err) if json => {
            println!(
                "{}",
                json!({"mode":"preview","complete":false,"can_start":null,"reason":err.to_string(),"volumes":[]})
            );
            return Ok(2);
        }
        Err(err) => return Err(err),
    };
    if json {
        println!(
            "{}",
            json!({"mode":"preview","complete":true,"can_start":d.blocked.is_none(),
            "nested":d.nested,"reason":d.blocked,"volumes":d.details,"discovery":discovery})
        );
    } else {
        println!(
            "{}",
            d.blocked
                .as_deref()
                .unwrap_or("Fits the current free space. No reservation made.")
        );
        for v in d.details {
            println!(
                "{}: {} MiB available, {} MiB required, {} MiB short",
                v["path"],
                v["available_bytes"].as_u64().unwrap() / MIB,
                v["required_bytes"].as_u64().unwrap().div_ceil(MIB),
                v["shortfall_bytes"].as_u64().unwrap().div_ceil(MIB)
            );
        }
    }
    Ok(0)
}

pub(super) fn acquire(
    base: &Path,
    volumes: &[Volume],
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
    let start = Instant::now();
    loop {
        let gate = File::open(&dir)?;
        let blocked = match gate.try_lock() {
            Ok(()) => {
                let decision = decide(volumes, &active(&dir, true)?, false)?;
                match decision.blocked {
                    Some(message) => message,
                    None if decision.nested => return Ok(None),
                    None => return Ok(Some(register(&dir, decision.claims, cmd)?)),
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
        };
        drop(gate);
        let left = wait.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Err(format!("guard refused to start: {blocked}").into());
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
        let jobs = vec![("job".into(), vec![(1, peak, floor), (2, gib, 0)])];
        assert!(budget(1, peak, floor, &vec![]).unwrap().required <= free);
        assert!(budget(1, peak, 0, &jobs).unwrap().required > free);
        assert_eq!(budget(1, 3 * gib, floor, &jobs).unwrap().required, free);
        assert_eq!(budget(2, 3 * gib, 0, &jobs).unwrap().required, 4 * gib);
        assert!(budget(1, u64::MAX, 1, &jobs).is_err());
    }
}
