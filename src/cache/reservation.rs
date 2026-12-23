//! Cooperative admission for explicit guards. No shared counter to repair on
//! crash. Each live reservation is a locked file, serialized by a directory lock.
use super::{
    MIB,
    observe::{Options, Volume},
    real_dir, space,
};
mod resources;
mod warm;
use crate::Result;
pub(crate) use resources::configure;
use resources::{Ticket, sidecar};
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
    receipt: Option<warm::Receipt>,
}
fn clear(path: &Path) -> io::Result<()> {
    fs::remove_file(path)?;
    let _ = fs::remove_file(path.with_extension("overlap"));
    let _ = fs::remove_file(path.with_file_name(format!(
        "res-{}",
        path.file_name().unwrap().to_string_lossy()
    )));
    Ok(())
}

impl Lease {
    pub(super) fn valid(&self, opts: &Options) -> bool {
        self.receipt.as_ref().is_none_or(|r| r.valid(opts))
    }
    pub(super) fn finish(
        &mut self,
        opts: &Options,
        volumes: &[Volume],
        success: bool,
    ) -> Result<bool> {
        let gate = File::open(self.path.parent().unwrap())?;
        if self.receipt.is_none() {
            return Ok(self.path.with_extension("overlap").try_exists()?);
        }
        let start = Instant::now();
        loop {
            match gate.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if start.elapsed() < Duration::from_millis(150) => {
                    std::thread::sleep(Duration::from_millis(2))
                }
                Err(e) => return Err(e.into()),
            }
        }
        let overlap = self.path.with_extension("overlap").try_exists()?;
        if success && let Some(receipt) = self.receipt.take() {
            receipt.finish(opts, volumes, overlap)?;
        }
        Ok(overlap)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        // The foreground command has finished. Do not let a background daemon
        // inheriting the descriptor hold this reservation indefinitely.
        if let Some(dir) = self.path.parent()
            && let Ok(gate) = File::open(dir)
            && gate.try_lock().is_ok()
        {
            let _ = clear(&self.path);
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
    let mut legacy = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if cleanup && legacy.len() < 64 && name.to_str().is_some_and(warm::legacy_name) {
            legacy.push(entry.path());
            continue;
        }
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
            Ok(()) if cleanup => clear(&entry.path())?, // exited before spawn or stale
            Ok(()) => (),
            Err(TryLockError::WouldBlock) => {
                let data = serde_json::from_reader(file.take(16384))?;
                jobs.push((token.to_owned(), data));
            }
            Err(TryLockError::Error(err)) => return Err(err.into()),
        }
    }
    // Never move a record while an older guard can still be writing it.
    // Already under the registration lock. Previews never migrate files.
    if jobs.is_empty() && !legacy.is_empty() {
        warm::migrate(dir, legacy);
    }
    Ok(jobs)
}

fn token() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| "cannot generate guard token")?;
    Ok(format!("{:032x}", u128::from_le_bytes(bytes)))
}
fn register(
    dir: &Path,
    claims: Claims,
    ad: &resources::Admission,
    cmd: &mut Command,
    mut receipt: Option<warm::Receipt>,
) -> Result<Lease> {
    let token = token()?;
    let path = dir.join(&token);
    let mut file = File::create_new(&path)?;
    file.lock()?;
    file.write_all(&serde_json::to_vec(&claims)?)?;
    let lease = Lease {
        file,
        path,
        receipt: None,
    };
    if ad.request != Default::default() {
        resources::save(&sidecar(dir, &token), &json!(ad.request))?;
    }
    for (id, other) in &ad.disk {
        if other.iter().any(|a| claims.iter().any(|b| a.0 == b.0)) {
            for path in [dir.join(id), lease.path.clone()] {
                let p = path.with_extension("overlap");
                if let Err(e) = File::create_new(p)
                    && e.kind() != io::ErrorKind::AlreadyExists
                {
                    return Err(e.into());
                }
            }
        }
    }
    if let Some(r) = &mut receipt {
        r.begin()?;
    }
    cmd.env(PARENT, token);
    // Keep the lock alive if the wrapper is killed during this command. Clear
    // CLOEXEC only in the forked child. fcntl is async-signal-safe.
    let fd = lease.file.as_raw_fd();
    unsafe {
        cmd.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut lease = lease;
    lease.receipt = receipt;
    Ok(lease)
}

struct Decision {
    claims: Claims,
    nested: bool,
    blocked: Option<String>,
    details: Vec<Value>,
    resources: Value,
}

// Preview and execution share the same calculation under the registration
// lock. Never attribute a change in free space to a particular running job.
fn decide(volumes: &[Volume], ad: &resources::Admission, explain: bool) -> Result<Decision> {
    let jobs = &ad.disk;
    let parent = env::var(PARENT).ok();
    let outer = jobs.iter().find(|(name, _)| Some(name) == parent.as_ref());
    let mut result = Decision {
        claims: Vec::new(),
        nested: outer.is_some(),
        blocked: None,
        details: Vec::new(),
        resources: Value::Null,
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
        let mut sibling_blocked = false;
        if let Some((_, claims)) = outer {
            let Some(&(_, allowance, _)) = claims
                .iter()
                .find(|&&(d, p, f)| id == d && peak <= p && volume.floor <= f)
            else {
                return Err("nested guard exceeds outer reservation. Declare all paths and budgets on the outer command".into());
            };
            if ad.siblings.get(&id).copied().unwrap_or(0) > allowance - peak {
                sibling_blocked = true;
                result.blocked = Some("nested disk budget in use".into());
            }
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
                "shortfall_bytes":deficit,"can_start":deficit==0 && !sibling_blocked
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

fn inspect(base: &Path, volumes: &mut [Volume], opts: &Options) -> Result<Decision> {
    let dir = base.join("reservations");
    let mut evaluate = |jobs: &Jobs| -> Result<Decision> {
        let mut ad = resources::evaluate(&dir, jobs, opts, None, false)?;
        warm::Receipt::select(&dir, opts, volumes, &mut ad.details)?;
        let mut result = decide(volumes, &ad, true)?;
        if let Some(why) = ad.blocked {
            result.blocked = Some(why.into());
        } else if result.blocked.is_some() {
            ad.details["blocked_by"] = json!("disk");
        }
        result.resources = ad.details;
        Ok(result)
    };
    for path in [base, dir.as_path()] {
        match path.symlink_metadata() {
            Ok(meta) if meta.is_dir() => (),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return evaluate(&Vec::new());
            }
            _ => return Err("invalid reservation directory".into()),
        }
    }
    // No creation, stale record removal or waiting in a read-only probe.
    let gate = File::open(&dir)?;
    gate.try_lock()
        .map_err(|_| "guard registration unavailable")?;
    evaluate(&active(&dir, false)?)
}

pub(super) fn preview(
    base: &Path,
    volumes: &mut [Volume],
    opts: &Options,
    json: bool,
    discovery: Option<Value>,
) -> Result<i32> {
    let d = match inspect(base, volumes, opts) {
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
            "resources":d.resources,"nested":d.nested,"reason":d.blocked,"volumes":d.details,"discovery":discovery})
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

fn setup(base: &Path) -> Result<()> {
    let dir = base.join("reservations");
    fs::create_dir_all(base)?;
    if !real_dir(base) {
        return Err("invalid cache root".into());
    }
    fs::create_dir_all(&dir)?;
    if !real_dir(&dir) {
        return Err("invalid reservations directory".into());
    }
    Ok(())
}

pub(super) fn acquire(
    base: &Path,
    volumes: &mut [Volume],
    wait: Duration,
    cmd: &mut Command,
    opts: &Options,
    info: &mut Value,
) -> Result<Option<Lease>> {
    setup(base)?;
    let dir = base.join("reservations");
    let mut ticket = None;
    let mut last_reason = Value::Null;
    let start = Instant::now();
    loop {
        let gate = File::open(&dir)?;
        let blocked = match gate.try_lock() {
            Ok(()) => {
                let jobs = active(&dir, true)?;
                let ad = resources::evaluate(&dir, &jobs, opts, ticket.as_ref(), true)?;
                *info = ad.details.clone();
                let mut receipt = warm::Receipt::select(&dir, opts, volumes, info)?;
                let mut decision = decide(volumes, &ad, false)?;
                if ad.blocked.is_none() && decision.blocked.is_none() && receipt.is_some() {
                    // Last evidence check under the same gate that publishes
                    // the lease. A changed marker must pay the cold budget.
                    receipt = warm::Receipt::select(&dir, opts, volumes, info)?;
                    decision = decide(volumes, &ad, false)?;
                }
                if ad.blocked.is_none() && decision.blocked.is_none() {
                    if let Some(q) = ticket.take() {
                        q.retire(&dir)?;
                    }
                    info["waited_for"] = last_reason;
                    return Ok(Some(register(&dir, decision.claims, &ad, cmd, receipt)?));
                }
                let reason = ad.blocked.unwrap_or("disk");
                last_reason = json!(reason);
                info["blocked_by"] = last_reason.clone();
                if matches!(reason, "nested_budget" | "over_limit") {
                    return Err(reason.into());
                }
                // A disk-ineligible waiter must not reserve a FIFO position
                // for jobs, memory or keys, even if it queued before a
                // change in free space or invalidation of a warm receipt.
                if decision.blocked.is_some() {
                    if let Some(q) = ticket.take() {
                        q.retire(&dir)?;
                    }
                } else if !wait.is_zero() && ticket.is_none() && ad.blocked.is_some() {
                    ticket = Some(Ticket::enqueue(&dir, ad.next, &ad.request)?);
                }
                decision
                    .blocked
                    .unwrap_or_else(|| format!("waiting for {reason}"))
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
