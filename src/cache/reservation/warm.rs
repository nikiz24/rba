//! Optional task receipts. A receipt is invalidated before launch and only
//! republished on success. History describes whole volumes, not process I/O.
use super::*;
use std::os::unix::fs::MetadataExt;

fn evidence(opts: &Options) -> Option<Value> {
    let path = env::current_dir().ok()?.join(opts.marker.as_ref()?);
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.nlink() != 1 || path.canonicalize().ok()? != path {
        return None;
    }
    let parent = crate::layout::instance(path.parent()?).ok()?;
    Some(json!([
        parent,
        meta.dev(),
        meta.ino(),
        meta.ctime(),
        meta.ctime_nsec(),
        meta.len(),
        crate::layout::key(path.to_str()?),
        opts.fingerprint.as_ref()?
    ]))
}

fn filename(task: &str) -> String {
    format!("task-{}.json", crate::layout::key(task))
}

pub(super) fn legacy_name(name: &str) -> bool {
    name.strip_prefix("task-")
        .and_then(|s| s.strip_suffix(".json"))
        .is_some_and(|s| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn present(path: &Path) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

// Keep the two admission scans proportional to live leases and waiters.
// Only move recognized records. Unrelated guards must remain usable even
// if a particular old receipt is invalid or its destination already exists.
pub(super) fn migrate(dir: &Path, paths: Vec<PathBuf>) {
    let history = dir.join("history");
    for old in paths {
        let Ok(Some(state)) = resources::read::<Value>(&old) else {
            continue;
        };
        let Some(task) = state["key"].as_str() else {
            continue;
        };
        let name = filename(task);
        if !old.ends_with(&name) {
            continue;
        }
        if !real_dir(&history) && fs::create_dir(&history).is_err() {
            return;
        }
        let dest = history.join(name);
        if matches!(present(&dest), Ok(false)) {
            let _ = fs::rename(old, dest);
        }
    }
}

fn path(dir: &Path, task: &str) -> Result<PathBuf> {
    let history = dir.join("history");
    if present(&history)? && !real_dir(&history) {
        return Err("invalid task history directory".into());
    }
    let name = filename(task);
    let old = dir.join(&name);
    let new = history.join(name);
    if present(&old)? {
        if present(&new)? {
            return Err("conflicting task histories".into());
        }
        return Ok(old);
    }
    Ok(new)
}

pub(super) struct Receipt {
    state: Value,
    path: PathBuf,
    tier: &'static str,
    proof: Option<Value>,
}

impl Receipt {
    pub(super) fn select(
        dir: &Path,
        opts: &Options,
        volumes: &mut [Volume],
        info: &mut Value,
    ) -> Result<Option<Self>> {
        let Some(task) = &opts.task else {
            return Ok(None);
        };
        let path = path(dir, task)?;
        let state: Value =
            resources::read(&path)?.unwrap_or_else(|| json!({"key":task,"samples":{}}));
        if state["key"] != *task {
            return Err("task identity mismatch".into());
        }
        // Validate both tiers before launch: finish mutates these maps
        // and must never panic on malformed persisted JSON.
        let tiers = state["samples"]
            .as_object()
            .ok_or("invalid usage history")?;
        for tier in tiers.values() {
            for series in tier.as_object().ok_or("invalid usage history")?.values() {
                let list = series.as_array().ok_or("invalid usage history")?;
                if list.len() > 16 || !list.iter().all(Value::is_u64) {
                    return Err("invalid usage history".into());
                }
            }
        }
        let proof = evidence(opts);
        let devices = json!(volumes.iter().map(|v| v.device).collect::<Vec<_>>());
        let reason = if proof.is_none() {
            "missing_marker"
        } else if state["receipt"].is_null() {
            "no_success"
        } else if state["receipt"] != json!([proof, devices]) {
            "changed_evidence"
        } else {
            "verified"
        };
        let tier = if reason == "verified" { "warm" } else { "cold" };
        let mut recommendations = Vec::new();
        for v in volumes {
            let main = if tier == "warm" { opts.warm } else { opts.cold };
            v.peak = if v.roles.contains(&"temp") {
                if v.roles.len() == 1 {
                    opts.temp.or(main)
                } else {
                    main.max(opts.temp)
                }
            } else {
                main
            };
            let mut both = json!({});
            for name in ["cold", "warm"] {
                let samples = &state["samples"][name][v.device.unwrap_or_default().to_string()];
                let drops: Vec<_> = samples
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_u64)
                    .collect();
                let max = drops.iter().max().copied();
                let min = drops.iter().min().copied();
                both[name] = json!({"count":drops.len(),"max_bytes":max,"min_bytes":min,
                    "spread_bytes":max.zip(min).map(|(a,b)|a-b),
                    "suggested_peak_bytes":max.filter(|_|drops.len()>=2).map(|n|n.saturating_add(opts.margin))});
            }
            recommendations.push(both);
        }
        info["cache"] = json!({"tier":tier,"reason":reason,"margin_bytes":opts.margin,
            "scope":"volume_only","volume_history":recommendations});
        Ok(Some(Self {
            state,
            path,
            tier,
            proof,
        }))
    }

    pub(super) fn valid(&self, opts: &Options) -> bool {
        self.tier == "cold" || self.proof == evidence(opts)
    }

    pub(super) fn begin(&mut self) -> Result<()> {
        let parent = self.path.parent().unwrap();
        if !real_dir(parent) {
            fs::create_dir(parent)?;
        }
        self.state["receipt"] = Value::Null;
        resources::save(&self.path, &self.state)
    }
    pub(super) fn finish(
        mut self,
        opts: &Options,
        volumes: &[Volume],
        overlap: bool,
    ) -> Result<()> {
        if volumes
            .iter()
            .any(|v| v.device.is_none() || space::device(&v.path) != v.device)
        {
            return Err("volume changed".into());
        }
        if !real_dir(self.path.parent().unwrap()) {
            return Err("invalid task history directory".into());
        }
        if let Some(marker) = evidence(opts) {
            self.state["receipt"] =
                json!([marker, volumes.iter().map(|v| v.device).collect::<Vec<_>>()]);
        }
        if !overlap {
            for volume in volumes {
                let Some(drop) = volume.drop_bytes() else {
                    continue;
                };
                let entry = &mut self.state["samples"][self.tier]
                    [volume.device.unwrap_or_default().to_string()];
                if entry.is_null() {
                    *entry = json!([]);
                }
                let list = entry.as_array_mut().ok_or("invalid usage history")?;
                if list.len() >= 16 {
                    list.remove(0);
                }
                list.push(json!(drop));
            }
        }
        resources::save(&self.path, &self.state)
    }
}
