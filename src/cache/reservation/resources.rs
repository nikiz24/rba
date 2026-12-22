//! Extra reservations have the same lifetime as the disk lease. State is read
//! and published under the reservations directory lock, never under a worker.
use super::*;
use std::collections::BTreeMap;
use std::io::ErrorKind;

pub(super) fn read<T: for<'a> serde_core::Deserialize<'a>>(p: &Path) -> Result<Option<T>> {
    match p.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Ok(m) if m.is_file() && m.len() <= 65536 => (),
        _ => return Err("invalid reservation metadata".into()),
    }
    Ok(Some(serde_json::from_reader(File::open(p)?.take(65537))?))
}

pub(super) fn save(p: &Path, data: &Value) -> Result<()> {
    let tmp = p.with_file_name(format!(".tmp-{}", token()?));
    let mut f = File::create_new(&tmp)?;
    let result = f
        .write_all(&serde_json::to_vec(data)?)
        .and_then(|_| fs::rename(&tmp, p));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    Ok(result?)
}

type Limits = (Option<u64>, Option<u64>);
fn limits(dir: &Path) -> Result<Limits> {
    Ok(read(&dir.join("limits.json"))?.unwrap_or_default())
}

pub(crate) fn configure(args: &[&str]) -> Result<()> {
    let base = super::super::root()?;
    let dir = base.join("reservations");
    let mut new = limits(&dir)?;
    if !args.is_empty() {
        let mut jobs = None;
        let mut mem = None;
        if args != ["--reset"] {
            for pair in args.chunks(2) {
                let [flag, n] = pair else {
                    return Err("expected a resource limit".into());
                };
                let number = n.parse::<u64>()?;
                if number == 0 {
                    return Err("limits must be positive".into());
                }
                match *flag {
                    "--jobs" if jobs.is_none() => jobs = Some(number),
                    "--memory-mib" if mem.is_none() => mem = Some(number),
                    _ => {
                        return Err(
                            "usage: rba limits [--jobs N] [--memory-mib N] | --reset".into()
                        );
                    }
                }
            }
        }
        setup(&base)?;
        let gate = File::open(&dir)?;
        gate.try_lock().map_err(|_| "registration busy")?;
        if !active(&dir, true)?.is_empty() || !waiters(&dir, true)?.is_empty() {
            return Err("active or queued guards".into());
        }
        new = (jobs, mem);
        save(&dir.join("limits.json"), &json!(new))?;
    }
    println!("{}", json!({"jobs":new.0,"memory_mib":new.1}));
    Ok(())
}

// CPU, MiB, exclusive key, parent token, task key. Keep the old disk file
// readable by disk-only clients. Missing metadata denotes a legacy guard.
type Record = (u64, u64, String, String, String);
pub(super) fn sidecar(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("res-{id}"))
}

pub(super) struct Ticket {
    file: File,
    pub(super) seq: u64,
}

impl Ticket {
    pub(super) fn enqueue(dir: &Path, seq: u64, request: &Record) -> Result<Self> {
        let path = dir.join(format!("queue-{seq}"));
        let mut file = File::create_new(path)?;
        file.lock()?;
        file.write_all(&serde_json::to_vec(request)?)?;
        Ok(Self { file, seq })
    }
    pub(super) fn retire(self, dir: &Path) -> Result<()> {
        fs::remove_file(dir.join(format!("queue-{}", self.seq)))?;
        self.file.unlock()?;
        Ok(())
    }
}

fn waiters(dir: &Path, clean: bool) -> Result<BTreeMap<u64, Record>> {
    let mut rows = BTreeMap::new();
    if !dir.exists() {
        return Ok(rows);
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(seq) = name.to_str().and_then(|n| n.strip_prefix("queue-")) else {
            continue;
        };
        if !entry.file_type()?.is_file() {
            return Err("invalid queue entry".into());
        }
        let f = File::open(entry.path())?;
        match f.try_lock() {
            Ok(()) if clean => fs::remove_file(entry.path())?,
            Ok(()) => (),
            Err(TryLockError::WouldBlock) => {
                rows.insert(seq.parse()?, serde_json::from_reader(f.take(2048))?);
            }
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
    }
    Ok(rows)
}

pub(super) struct Admission {
    pub(super) next: u64,
    pub(super) request: Record,
    pub(super) blocked: Option<&'static str>,
    pub(super) details: Value,
    pub(super) disk: Jobs,
    pub(super) siblings: BTreeMap<u64, u64>,
}

fn conflict(a: &Record, b: &Record) -> bool {
    (!a.2.is_empty() && a.2 == b.2) || (!a.4.is_empty() && a.4 == b.4)
}

pub(super) fn evaluate(
    dir: &Path,
    jobs: &Jobs,
    opts: &Options,
    ticket: Option<&Ticket>,
    clean: bool,
) -> Result<Admission> {
    let caps = limits(dir)?;
    let mut records = BTreeMap::new();
    for (name, _) in jobs {
        // A disk-only client cannot declare its cost. Charge it the full
        // configured budget until its old-style lease disappears.
        let mut legacy = Record::default();
        legacy.0 = caps.0.unwrap_or(0);
        legacy.1 = caps.1.unwrap_or(0);
        records.insert(name.clone(), read(&sidecar(dir, name))?.unwrap_or(legacy));
    }
    let outer = env::var(PARENT)
        .ok()
        .filter(|name| records.contains_key(name));
    let parent = outer.as_deref().unwrap_or("");
    let mut request = (
        opts.jobs.unwrap_or_default(),
        opts.memory.unwrap_or_default(),
        opts.exclusive.clone().unwrap_or_default(),
        parent.to_owned(),
        opts.task.clone().unwrap_or_default(),
    );
    let mut cap = caps;
    let mut invalid = None;
    let mut ancestry = Vec::new();
    if let Some(rec) = records.get(parent) {
        cap = ((rec.0 > 0).then_some(rec.0), (rec.1 > 0).then_some(rec.1));
        if request.0 > rec.0
            || request.1 > rec.1
            || (!request.2.is_empty() && request.2 != rec.2)
            || !request.4.is_empty()
        {
            invalid = Some("nested_budget");
        }
        if request.2.is_empty() {
            request.2.clone_from(&rec.2);
        }
        if request.0 == 0 {
            request.0 = rec.0;
        }
        if request.1 == 0 {
            request.1 = rec.1;
        }
        let mut id = parent;
        while let Some(r) = records.get(id) {
            if ancestry.contains(&id) {
                return Err("invalid reservation ancestry".into());
            }
            ancestry.push(id);
            id = &r.3;
        }
    }
    // Unspecified top-level costs conservatively consume an entire configured
    // dimension. No default limits or child environment changes.
    if request.0 == 0 {
        request.0 = cap.0.unwrap_or_default();
    }
    if request.1 == 0 {
        request.1 = cap.1.unwrap_or_default();
    }
    let mut used = (0u64, 0u64);
    let mut siblings = BTreeMap::<u64, u64>::new();
    let mut disk = vec![];
    let mut competing = vec![];
    for (id, claims) in jobs {
        let rec = &records[id];
        let root = rec.3.is_empty() || !records.contains_key(&rec.3);
        if root || ancestry.contains(&id.as_str()) {
            disk.push((id.clone(), claims.clone()));
        }
        if (parent.is_empty() && root) || (!parent.is_empty() && rec.3 == parent) {
            used.0 = used.0.saturating_add(rec.0);
            used.1 = used.1.saturating_add(rec.1);
            if !parent.is_empty() {
                for &(device, peak, _) in claims {
                    let n = siblings.entry(device).or_default();
                    *n = n.checked_add(peak).ok_or("nested peak overflow")?;
                }
            }
            competing.push(rec);
        }
    }
    let free = (
        cap.0.map(|x| x.saturating_sub(used.0)),
        cap.1.map(|x| x.saturating_sub(used.1)),
    );
    let occupied = |r: &Record| competing.iter().any(|a| conflict(r, a));
    let queue = waiters(dir, clean)?;
    let next = queue
        .keys()
        .next_back()
        .copied()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or("queue overflow")?;
    let mut blocked = invalid;
    if blocked.is_none() {
        blocked = if cap.0.is_some_and(|n| request.0 > n) || cap.1.is_some_and(|n| request.1 > n) {
            Some("over_limit")
        } else if occupied(&request) {
            Some("exclusive")
        } else if free.0.is_some_and(|n| request.0 > n) {
            Some("jobs")
        } else if free.1.is_some_and(|n| request.1 > n) {
            Some("memory")
        }
        // FIFO among contenders for a common resource. An older request
        // blocked on its key cannot hold up an unrelated available key.
        else if queue.range(..ticket.map_or(next, |t| t.seq)).any(|(_, r)| {
            r.3 == parent
                && (conflict(&request, r) || (!occupied(r) && (cap.0.is_some() || cap.1.is_some())))
        }) {
            Some("queue")
        } else {
            None
        };
    }
    let details = json!({"requested_jobs":request.0,"requested_memory_mib":request.1,
        "jobs_limit":cap.0,"memory_limit_mib":cap.1,"available_jobs":free.0,
        "available_memory_mib":free.1,"exclusive":!request.2.is_empty(),
        "nested":!parent.is_empty(),"blocked_by":blocked});
    Ok(Admission {
        next,
        request,
        blocked,
        details,
        disk,
        siblings,
    })
}
