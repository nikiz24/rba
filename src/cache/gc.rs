mod usage;
use super::{
    DAY, MIB, Policy, TOUCH,
    locks::{cargo_locks, same_volume},
    open_owner, real_dir, space, storage,
};
use crate::{Result, layout, metadata};
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

struct Part {
    path: PathBuf,
    bytes: u64,
    // Only crate directories are selected by modification time.
    modified: Option<SystemTime>,
}

struct Incremental {
    whole: Part,
    crates: Vec<Part>,
}

// These direct children of an already disposable incremental directory are
// independent rustc crate caches. Never split a compiler session or infer
// which files in deps/, .fingerprint/ or build/ are stale.
fn crate_cache(path: &Path) -> bool {
    let Some((name, hash)) = path
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.rsplit_once('-'))
    else {
        return false;
    };
    !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && hash.len() == 13
        && hash
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

// A build script can create arbitrary directories with this name. Only
// consider direct profile children and one target-triple level below root.
// Cargo 1.91 uses .cargo-lock, also present in some final-output
// directories. Only trust that older marker alongside both build subtrees.
fn incremental_dir(root: &Path, path: &Path) -> bool {
    if path.file_name().is_none_or(|s| s != "incremental") {
        return false;
    }
    let Some(profile) = path.parent() else {
        return false;
    };
    let Ok(relative) = profile.strip_prefix(root) else {
        return false;
    };
    if relative == Path::new("debug") {
        return true;
    }
    match relative.components().count() {
        1 => (),
        2 => {
            let triple = profile.parent().unwrap();
            // A profile's own build/, examples/, or incremental/ subtree
            // can never be a target triple, even if it contains a fake lock.
            if matches!(
                triple.file_name().and_then(|s| s.to_str()),
                Some("debug" | "release")
            ) || [".cargo-build-lock", ".cargo-lock"].iter().any(|name| {
                !matches!(triple.join(name).symlink_metadata(), Err(e) if e.kind()==io::ErrorKind::NotFound)
            }) {
                return false;
            }
        }
        _ => return false,
    }
    match profile.join(".cargo-build-lock").symlink_metadata() {
        Ok(meta) => meta.is_file(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            profile
                .join(".cargo-lock")
                .symlink_metadata()
                .is_ok_and(|m| m.is_file())
                && real_dir(&profile.join("deps"))
                && real_dir(&profile.join(".fingerprint"))
        }
        Err(_) => false,
    }
}

struct Scan<'a> {
    root: &'a Path,
    parts: &'a mut Vec<Incremental>,
}

fn size(
    dir: &Path,
    pace: &mut Option<u32>,
    scan: &mut Option<Scan<'_>>,
    mut usage: Option<&mut usage::Usage>,
    depth: u16,
) -> io::Result<u64> {
    if depth > 128 {
        return Err(io::Error::other("directory nesting limit"));
    }
    let mut bytes = 0_u64;
    let profile = scan.as_ref().is_some_and(|s| incremental_dir(s.root, dir));
    let mut splittable = profile;
    let mut crates = Vec::new();
    #[cfg(unix)]
    let parent = dir.metadata()?;
    for entry in fs::read_dir(dir)? {
        if let Some(left) = pace {
            *left -= 1;
            if *left == 0 {
                std::thread::sleep(Duration::from_millis(5));
                *left = 512;
            }
        }
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            let meta = entry.metadata()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.dev() != parent.dev() {
                    return Err(io::Error::other("nested mount"));
                }
            }
            let path = entry.path();
            let child = size(&path, pace, scan, usage.as_deref_mut(), depth + 1)?;
            if splittable {
                let stamp = meta.modified().ok();
                if !crate_cache(&path) || stamp.is_none() {
                    splittable = false;
                } else if child > 0 {
                    crates.push(Part {
                        path,
                        bytes: child,
                        modified: stamp,
                    });
                }
            }
            bytes = bytes.saturating_add(child);
        } else {
            // Unknown entries (including links) keep the original profile
            // granularity. Never account for a child and its parent twice.
            splittable = false;
            if kind.is_file() {
                let meta = entry.metadata()?;
                if let Some(tally) = usage.as_deref_mut() {
                    tally.file(&meta);
                }
                bytes = bytes.saturating_add(meta.len());
            }
        }
    }
    if profile
        && bytes > 0
        && let Some(scan) = scan
    {
        if !splittable || crates.len() < 2 {
            crates = Vec::new();
        } else {
            crates.sort_unstable_by(|a, b| {
                a.modified
                    .cmp(&b.modified)
                    .then_with(|| a.path.cmp(&b.path))
            });
        }
        scan.parts.push(Incremental {
            whole: Part {
                path: dir.to_owned(),
                bytes,
                modified: None,
            },
            crates,
        });
    }
    Ok(bytes)
}

const USAGE: &str = "usage-v1";

// Every managed build invalidates its own estimate under the shared owner
// lease. Only strict post-build collection reads it, under an exclusive lock.
// Explicit status/GC and daily maintenance always take live measurements.
pub(super) fn invalidate(dir: &Path) -> io::Result<()> {
    match fs::remove_file(dir.join(USAGE)) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

fn estimate(dir: &Path) -> Option<(u64, u64)> {
    let path = dir.join(USAGE);
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > 64 {
        return None;
    }
    let (total, part) = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    (part <= total).then_some((total, part))
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Status,
    Preview,
    Apply,
    Daily,
    Enforce,
}

impl Mode {
    fn write(self) -> bool {
        matches!(self, Self::Apply | Self::Daily | Self::Enforce)
    }
    fn quiet(self) -> bool {
        matches!(self, Self::Daily | Self::Enforce)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum State {
    Interrupted,
    Expired,
    Cold,
    Recent,
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Keep,
    Trim(u64),
    Remove,
}

struct Entry {
    dir: PathBuf,
    path: PathBuf,
    owner: String,
    stamp: SystemTime,
    state: State,
    bytes: u64,
    incremental: u64,
    parts: Vec<Incremental>,
    busy: bool,
    estimated: bool,
}

impl Entry {
    fn measure(&mut self, mode: Mode, pace: &mut Option<u32>) -> Result<()> {
        let (file, owner) = open_owner(&self.dir)?;
        if owner != self.owner {
            return Err("owner changed".into());
        }
        self.busy = file.try_lock().is_err();
        if self.busy && mode.quiet() {
            // Wait for the last builder to report a stable size.
            self.bytes = 0;
            self.incremental = 0;
            return Ok(());
        }
        same_volume(&self.dir, &self.path)?;
        if mode == Mode::Enforce
            && self.state > State::Expired
            && !self.estimated
            && let Some((bytes, incremental)) = estimate(&self.dir)
        {
            self.estimated = true;
            self.bytes = bytes;
            self.incremental = incremental;
            return Ok(());
        }
        if !self.busy && cargo_locks(&self.path)?.is_none() {
            self.busy = true;
            if mode.quiet() {
                self.bytes = 0;
                self.incremental = 0;
                return Ok(());
            }
        }
        // Daily scans are throttled. Never make a new build wait for them.
        // Only a writer publishing a reusable estimate needs the lock here.
        if mode != Mode::Enforce {
            drop(file);
        }
        if self.state == State::Interrupted {
            self.bytes = size(&self.path, pace, &mut None, None, 0)?;
            return Ok(());
        }
        self.parts.clear();
        self.bytes = size(
            &self.path,
            pace,
            &mut Some(Scan {
                root: &self.path,
                parts: &mut self.parts,
            }),
            None,
            0,
        )?;
        self.parts.sort_unstable_by(|a, b| {
            b.whole
                .bytes
                .cmp(&a.whole.bytes)
                .then_with(|| a.whole.path.cmp(&b.whole.path))
        });
        self.incremental = self
            .parts
            .iter()
            .fold(0u64, |total, p| total.saturating_add(p.whole.bytes));
        if mode == Mode::Enforce
            && self.state != State::Expired
            && let Ok(mut file) = File::create_new(self.dir.join(USAGE))
        {
            let _ = write!(file, "[{},{}]", self.bytes, self.incremental);
        }
        Ok(())
    }

    fn eligible(&self, policy: Policy) -> bool {
        !self.busy && (self.state == State::Cold || self.state == State::Recent && policy.strict)
    }

    fn choose(&self, policy: Policy, excess: u64, trimmable: u64) -> Action {
        if self.state <= State::Expired {
            return Action::Remove;
        }
        if !self.eligible(policy) || excess == 0 {
            return Action::Keep;
        }
        if excess > trimmable {
            Action::Remove
        } else if self.incremental > 0 {
            Action::Trim(excess)
        } else {
            Action::Keep
        }
    }

    // Prefer the fewest profiles. For the last profile, keep newer crate
    // caches when only part of its incremental data is needed.
    fn trim_parts(&self, mut left: u64) -> Vec<&Part> {
        let mut chosen = Vec::new();
        for (i, part) in self.parts.iter().enumerate() {
            if part.whole.bytes < left {
                chosen.push(&part.whole);
                left -= part.whole.bytes;
                continue;
            }
            let rest = &self.parts[i..];
            let n = rest.partition_point(|p| p.whole.bytes >= left);
            let last = &rest[n - 1];
            let mut count = 0;
            for unit in &last.crates {
                count += 1;
                left = left.saturating_sub(unit.bytes);
                if left == 0 {
                    break;
                }
            }
            if count < last.crates.len() {
                chosen.extend(&last.crates[..count]);
            } else {
                chosen.push(&last.whole);
            }
            break;
        }
        chosen
    }

    fn reclaim(&self, action: Action, apply: bool) -> Result<(&'static str, u64)> {
        if self.busy {
            return Ok(("busy", 0));
        }
        if action == Action::Keep {
            return Ok(("keep", 0));
        }
        let (file, current) = open_owner(&self.dir)?;
        if file.try_lock().is_err() {
            return Ok(("busy", 0));
        }
        if current != self.owner || file.metadata()?.modified()? != self.stamp {
            return Ok(("changed", 0));
        }
        same_volume(&self.dir, &self.path)?;
        // Recheck under the exclusive RBA lease and hold the Cargo locks
        // until the selected directories have been detached.
        let Some(locks) = cargo_locks(&self.path)? else {
            return Ok(("busy", 0));
        };
        if self.state == State::Interrupted {
            if !apply {
                return Ok(("would-recover", self.bytes));
            }
            // Already detached by a previous collector. GC writers are
            // serialized, so a live collector cannot still be deleting it.
            drop(locks);
            drop(file);
            fs::remove_dir_all(&self.path)?;
            return Ok(("recovered", self.bytes));
        }
        let (parts, bytes, preview, done) = if let Action::Trim(excess) = action {
            let parts = self.trim_parts(excess);
            if parts.is_empty() {
                return Err("missing incremental measurement".into());
            }
            let mut bytes = 0u64;
            for part in &parts {
                // Revalidate every parent under the exclusive lease, including
                // the optional target triple. Never rename through a symlink.
                let mut parent = self.path.clone();
                for component in part.path.strip_prefix(&self.path)?.components() {
                    parent.push(component);
                    same_volume(&self.path, &parent)?;
                }
                let profile = if let Some(stamp) = part.modified {
                    if !crate_cache(&part.path)
                        || part.path.symlink_metadata()?.modified()? != stamp
                    {
                        return Ok(("changed", 0));
                    }
                    part.path.parent().ok_or("missing incremental parent")?
                } else {
                    &part.path
                };
                if !incremental_dir(&self.path, profile) {
                    return Ok(("changed", 0));
                }
                bytes = bytes.saturating_add(part.bytes);
            }
            (parts, bytes, "would-trim", "trimmed")
        } else {
            (Vec::new(), self.bytes, "would-remove", "removed")
        };
        if !apply {
            return Ok((preview, bytes));
        }
        let trash = self.dir.join(format!(".collect-{}", std::process::id()));
        match trash.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            _ => return Err("collection path occupied".into()),
        }
        invalidate(&self.dir)?;
        match parts.as_slice() {
            [] => fs::rename(&self.path, &trash)?,
            [one] => fs::rename(&one.path, &trash)?,
            many => {
                // Leave a normal recoverable .collect-PID on interruption.
                fs::create_dir(&trash)?;
                for (i, part) in many.iter().enumerate() {
                    fs::rename(&part.path, trash.join(i.to_string()))?;
                }
            }
        }
        drop(locks);
        drop(file);
        fs::remove_dir_all(trash)?;
        Ok((done, bytes))
    }
}

#[derive(Default)]
struct Report {
    selection: usage::Usage,
    entries: Vec<Value>,
    errors: Vec<Value>,
    total: u64,
    interrupted: u64,
    remaining: u64,
}

impl Report {
    fn error(&mut self, path: &Path, err: impl std::fmt::Display) {
        self.errors
            .push(json!({"path":path.to_string_lossy(),"error":err.to_string()}));
    }
    fn record(
        &mut self,
        item: &Entry,
        label: &str,
        selected: u64,
        action: Action,
        age: u64,
        json: bool,
    ) {
        let owner = layout::workspace(&item.owner).unwrap_or(&item.owner);
        let clippy = item.owner.starts_with(layout::CLIPPY);
        let wrapped = item.owner.starts_with(layout::WRAPPED);
        let parts = if let Action::Trim(excess) = action
            && matches!(label, "would-trim" | "trimmed")
        {
            item.trim_parts(excess)
        } else {
            Vec::new()
        };
        if label.starts_with("would-") {
            for path in parts
                .iter()
                .map(|part| &part.path)
                .chain(parts.is_empty().then_some(&item.path))
            {
                if let Err(err) = self.selection.measure(path) {
                    self.error(path, err);
                }
            }
        }
        let paths = parts
            .into_iter()
            .filter_map(|p| p.path.strip_prefix(&item.path).ok())
            .map(Path::to_string_lossy)
            .collect::<Vec<_>>();
        if json {
            self.entries.push(json!({
                "owner":owner,"clippy":clippy,"wrapped":wrapped,"trim_paths":paths,"path":item.path.to_string_lossy(),"action":label,
                "last_used_unix":item.stamp.duration_since(SystemTime::UNIX_EPOCH).ok().map(|d|d.as_secs()),
                "age_days":age, "bytes":item.bytes, "incremental_bytes":item.incremental,
                "selected_bytes":selected,"state":match item.state {
                    State::Interrupted=>"interrupted",State::Expired=>"expired",
                    State::Cold=>"cold",State::Recent=>"recent",
                }
            }));
            #[cfg(unix)]
            if let Some(id) = super::pool::toolchain::token(&item.dir.join("toolchain-v1"))
                && let Some(entry) = self.entries.last_mut()
            {
                entry["partition"] = json!(id);
            }
        } else {
            let (bytes, detail, amount) = if matches!(label, "would-trim" | "trimmed") {
                (selected, "of total", item.bytes)
            } else {
                (item.bytes, "incremental", item.incremental)
            };
            let kind = if clippy {
                "Clippy · "
            } else if wrapped {
                "Wrapper · "
            } else {
                ""
            };
            println!(
                "{label:14} {:8.1} MiB  {age:3}d  {kind}{owner:?}  ({detail} {:.1} MiB)",
                bytes as f64 / MIB as f64,
                amount as f64 / MIB as f64
            );
            for path in paths {
                println!("               {path:?}");
            }
        }
    }
}

// Only exact staging names inside a verified, lease-protected owner slot.
fn interrupted(name: &str) -> bool {
    name.strip_prefix(".collect-")
        .or_else(|| name.strip_prefix(".snapshot-"))
        .is_some_and(|pid| {
            pid.parse::<u32>()
                .is_ok_and(|n| n > 0 && n.to_string() == pid)
        })
}

fn inventory(base: &Path, ttl: u64, now: SystemTime, report: &mut Report) -> Result<Vec<Entry>> {
    let mut items = Vec::new();
    if !base.try_exists()? {
        return Ok(items);
    }
    if !real_dir(base) {
        return Err("invalid cache root".into());
    }
    for child in fs::read_dir(base)? {
        let dir = child?.path();
        let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.len() != 16 || !name.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let (file, owner) = match open_owner(&dir) {
            Ok(pair) => pair,
            Err(err) => {
                report.error(&dir, err);
                continue;
            }
        };
        if let Err(err) = same_volume(base, &dir) {
            report.error(&dir, err);
            continue;
        }
        let stamp = file.metadata()?.modified()?;
        let age = now
            .duration_since(stamp)
            .unwrap_or_default()
            .saturating_sub(TOUCH)
            .as_secs();
        let children = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) => {
                report.error(&dir, err);
                continue;
            }
        };
        for child in children {
            let child = match child {
                Ok(entry) => entry,
                Err(err) => {
                    report.error(&dir, err);
                    continue;
                }
            };
            let name = child.file_name();
            let state = if name == "build" {
                if age >= ttl {
                    State::Expired
                } else if age >= DAY {
                    State::Cold
                } else {
                    State::Recent
                }
            } else if name.to_str().is_some_and(interrupted) {
                State::Interrupted
            } else {
                continue;
            };
            // Only real directories belong to the collector. In particular a
            // symlink with a plausible name never authorizes its target.
            if !child.file_type()?.is_dir() {
                continue;
            }
            items.push(Entry {
                dir: dir.clone(),
                path: child.path(),
                owner: owner.clone(),
                state,
                stamp,
                bytes: 0,
                incremental: 0,
                parts: Vec::new(),
                busy: false,
                estimated: false,
            });
        }
    }
    Ok(items)
}

pub(super) fn writer(base: &Path) -> Result<File> {
    let path = base.join("gc.lock");
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        _ => return Err("invalid collector lock".into()),
    }
    let file = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

// A one-shot free-space target is independent of the normal size/age policy.
// Preview and apply use the same logical ceiling. Never chase concurrent writes
// or sparse files by silently expanding a plan to more caches.
struct Recovery {
    target: u64,
    before: u64,
}

impl Recovery {
    fn new(base: &Path, reserve: u64, requested: Option<u64>) -> Result<Self> {
        let stats = space::stats(base)?;
        let target = requested.unwrap_or_else(|| space::goal(stats.total_space(), reserve));
        if target == 0 || target < reserve || target >= space::capacity(&stats) {
            return Err("free-space goal must be positive, at least the reserve and below the usable filesystem capacity".into());
        }
        Ok(Self {
            target,
            before: stats.available_space(),
        })
    }

    fn deficit(&self) -> u64 {
        self.target.saturating_sub(self.before)
    }
}

fn collect(
    base: &Path,
    policy: Policy,
    mode: Mode,
    json: bool,
    recovery: Option<&Recovery>,
) -> Result<Report> {
    let mut report = Report::default();
    if !base.try_exists()? {
        return Ok(report);
    }
    if !real_dir(base) {
        return Err("invalid cache root".into());
    }
    let _writer = if mode.write() {
        Some(writer(base)?)
    } else {
        None
    };
    let now = SystemTime::now();
    let mut items = inventory(base, policy.ttl, now, &mut report)?;
    if mode == Mode::Daily && !policy.strict && !items.iter().any(|i| i.state == State::Cold) {
        items.retain(|i| i.state != State::Recent);
    }
    let mut pace = (mode == Mode::Daily).then_some(512);
    let mut measure = |item: &mut Entry| {
        if let Err(err) = item.measure(mode, &mut pace) {
            report.error(&item.path, err);
            return false;
        }
        true
    };
    items.retain_mut(&mut measure);
    let total = |entries: &[Entry]| {
        entries
            .iter()
            .fold(0u64, |n, item| n.saturating_add(item.bytes))
    };
    // Estimates can only avoid work when everything fits. Before evicting
    // for budget reasons, verify actual sizes and mount boundaries.
    if mode == Mode::Enforce && total(&items) > policy.budget {
        items.retain_mut(|item| !item.estimated || measure(item));
    }
    report.total = total(&items);
    // Strict automatic GC defers busy builds to the last lease. Do not
    // evict unrelated idle builds for the same busy bytes in a manual preview.
    let mut deferred = 0u64;
    let mut trimmable = 0u64;
    for item in &items {
        if policy.strict && item.busy {
            deferred = deferred.saturating_add(item.bytes);
        }
        if item.state == State::Interrupted {
            report.interrupted = report.interrupted.saturating_add(item.bytes);
        }
        if item.eligible(policy) {
            trimmable = trimmable.saturating_add(item.incremental);
        }
    }
    // Reclaim detached data first. In strict mode, a build that cannot fit
    // even without incremental data must not evict every smaller project.
    let priority = |item: &Entry| {
        let rank = match item.state {
            State::Interrupted => 0,
            State::Expired => 1,
            _ if recovery.is_none()
                && policy.strict
                && item.eligible(policy)
                && item.bytes.saturating_sub(item.incremental) > policy.budget =>
            {
                2
            }
            _ => 3,
        };
        (rank, item.stamp)
    };
    items.sort_unstable_by(|a, b| {
        priority(a)
            .cmp(&priority(b))
            .then_with(|| a.path.cmp(&b.path))
    });
    report.remaining = report.total;
    let mut needed = recovery.map_or(0, Recovery::deficit);
    for item in items {
        let excess = if let Some(goal) = recovery {
            if mode.write() && needed != 0 && !item.busy {
                needed = needed.min(goal.target.saturating_sub(storage::available(base)?));
            }
            needed
        } else {
            report
                .remaining
                .saturating_sub(deferred)
                .saturating_sub(policy.budget)
        };
        let action = if mode == Mode::Status || (recovery.is_some() && excess == 0) {
            Action::Keep
        } else {
            item.choose(policy, excess, trimmable)
        };
        if item.eligible(policy) {
            trimmable = trimmable.saturating_sub(item.incremental)
        }
        if mode.quiet() && action == Action::Keep {
            continue;
        }
        let (label, selected) = match item.reclaim(action, mode.write()) {
            Ok(("keep", 0)) if item.state == State::Interrupted => ("interrupted", 0),
            Ok(out) => out,
            Err(err) => {
                report.error(&item.path, err);
                ("failed", 0)
            }
        };
        report.remaining = report.remaining.saturating_sub(selected);
        needed = needed.saturating_sub(selected);
        if !mode.quiet() {
            let age = now.duration_since(item.stamp).unwrap_or_default().as_secs() / DAY;
            report.record(&item, label, selected, action, age, json);
        }
    }
    Ok(report)
}

pub(super) fn daily(base: &Path, policy: Policy) -> Result<()> {
    let report = collect(base, policy, Mode::Daily, false, None)?;
    if !report.errors.is_empty() {
        return Err("incomplete daily collection".into());
    }
    Ok(())
}

pub(super) fn enforce(base: &Path, policy: Policy) -> Result<()> {
    let report = collect(base, policy, Mode::Enforce, false, None)?;
    if !report.errors.is_empty() || report.remaining > policy.budget {
        return Err("budget could not be verified, see 'rba gc --json'".into());
    }
    Ok(())
}

// External sizes are informational only and are never GC candidates.
fn default_target() -> Option<PathBuf> {
    let meta = metadata::layout().ok()?;
    let target = Path::new(meta["workspace_root"].as_str()?).join("target");
    (Path::new(meta["target_directory"].as_str()?) == target).then_some(target)
}

pub(super) fn external(target: Option<PathBuf>) -> Vec<Value> {
    let mut paths = Vec::new();
    if let Some(home) = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".cargo")))
    {
        paths.extend([home.join("registry"), home.join("git")]);
    }
    paths.extend(target);
    paths
        .into_iter()
        .filter(|p| real_dir(p))
        .map(|dir| match size(&dir, &mut None, &mut None, None, 0) {
            Ok(bytes) => json!({"path":dir.to_string_lossy(),"bytes":bytes}),
            Err(err) => json!({"path":dir.to_string_lossy(),"error":err.to_string()}),
        })
        .collect()
}

fn as_json(
    report: &Report,
    policy: Policy,
    mode: Mode,
    available: Option<u64>,
    external: &[Value],
) -> Value {
    let selected = report.total - report.remaining;
    let excess = report.remaining.saturating_sub(policy.budget);
    let deficit = available.map(|v| policy.reserve.saturating_sub(v));
    let mut out = json!({
        "mode":if mode==Mode::Status {"status"} else if mode.write(){"apply"} else {"preview"},
        "strict":policy.strict,"automatic":super::auto_enabled(),
        "budget_bytes":policy.budget,"managed_bytes":report.total,"interrupted_bytes":report.interrupted,
        "over_budget_bytes":report.total.saturating_sub(policy.budget),
        "selected_bytes":selected,"remaining_bytes":report.remaining,"remaining_over_budget_bytes":excess,
        "available_bytes":available,"min_free_bytes":policy.reserve,"free_deficit_bytes":deficit,
        "complete":report.errors.is_empty(),"errors":report.errors,
        "entries":report.entries,"unmanaged":external
    });
    if mode == Mode::Preview {
        report.selection.preview(&mut out, selected);
    }
    out
}
pub(super) fn preview(base: &Path, policy: Policy) -> Result<Value> {
    let report = collect(base, policy, Mode::Preview, true, None)?;
    Ok(as_json(
        &report,
        policy,
        Mode::Preview,
        super::storage::available(base).ok(),
        &[],
    ))
}

pub fn report(gc: bool, args: &[&str]) -> Result<()> {
    if gc && matches!(args, ["-h" | "--help"]) {
        println!(
            "usage: rba gc [--strict | --aggressive [--min-free-mib N]] [--dry-run | --apply] [--json]\nPreview by default. --strict includes recent idle caches for the size budget.\n--aggressive targets available space once, even under budget. The default goal is 10% of capacity capped at 4 GiB, raised to the configured reserve.\n--apply removes managed data only. Exit 2 if the free-space goal is not confirmed. Inspect target_met and target_deficit_bytes."
        );
        return Ok(());
    }
    let base = super::root()?;
    let mut policy = Policy::load(&base)?;
    let mut json = false;
    let mut mode = if gc { Mode::Preview } else { Mode::Status };
    let aggressive = gc && args.contains(&"--aggressive");
    let mut requested = None;
    let mut extra = Vec::new();
    let mut apps = false;
    let mut options = args.iter().enumerate();
    while let Some((i, arg)) = options.next() {
        if *arg != "--path" && args[..i].contains(arg) {
            return Err("duplicate option".into());
        }
        match *arg {
            "--apps" if !gc => apps = true,
            "--path" if !gc && extra.len() < 32 => {
                let (_, path) = options
                    .next()
                    .filter(|(_, s)| !s.is_empty())
                    .ok_or("expected a read-only directory")?;
                extra.push(PathBuf::from(path));
            }
            "--json" => json = true,
            "--strict" if gc && !aggressive => policy.strict = true,
            "--aggressive" if gc => policy.strict = true,
            "--min-free-mib" if aggressive => {
                let (_, value) = options.next().ok_or("expected a MiB count")?;
                requested = Some(
                    value
                        .parse::<u64>()?
                        .checked_mul(MIB)
                        .ok_or("MiB value too large")?,
                );
            }
            "--apply" if gc && !args.contains(&"--dry-run") => mode = Mode::Apply,
            "--dry-run" if gc => (),
            _ => return Err(format!("unexpected option {arg}").into()),
        }
    }
    if (apps || !extra.is_empty()) && !json {
        return Err("use rba status --json [--apps] [--path DIR]".into());
    }
    let discovery = apps.then(crate::apps::Discovery::scan).transpose()?;
    if let Some(scan) = &discovery {
        extra.extend(scan.outputs.iter().cloned());
    }
    let recovery = aggressive
        .then(|| Recovery::new(&base, policy.reserve, requested))
        .transpose()?;
    let report = collect(&base, policy, mode, json, recovery.as_ref())?;
    let target = if gc { None } else { default_target() };
    let external = if gc {
        Vec::new()
    } else {
        external(target.clone())
    };
    let available = super::storage::available(&base).ok();
    let selected = report.total - report.remaining;
    let excess = report.remaining.saturating_sub(policy.budget);
    let met = recovery
        .as_ref()
        .and_then(|goal| available.map(|n| n >= goal.target));
    if json {
        let mut out = as_json(&report, policy, mode, available, &external);
        if !gc {
            usage::status(&mut out, &report, &extra, target.as_deref());
            if let Some(scan) = &discovery {
                out["discovery"] = scan.summary();
                if out["read_only"].is_null() {
                    out["read_only"] = json!([]);
                }
                if !scan.complete() {
                    out["complete"] = json!(false);
                }
            }
            if out["possible_duplicates"]
                .as_array()
                .is_some_and(|v| !v.is_empty())
            {
                let route = super::doctor::inspect(&base, policy, &["check"])?;
                out["default_check"] = json!({"route":route["route"],"reason":route["reason"],"build_dir":route["build_dir"]});
            }
        }
        if let Some(goal) = &recovery {
            out["strategy"] = json!("free_space");
            out["target_free_bytes"] = json!(goal.target);
            out["available_before_bytes"] = json!(goal.before);
            out["target_deficit_bytes"] = json!(available.map(|n| goal.target.saturating_sub(n)));
            out["target_met"] = json!(met);
            if !mode.write() {
                out["estimated_shortfall_bytes"] = json!(
                    out["estimated_reclaimable_bytes"]
                        .as_u64()
                        .map(|n| goal.deficit().saturating_sub(n))
                );
            }
        }
        println!("{out}");
    } else {
        if mode == Mode::Preview {
            let mut out = json!({"complete":report.errors.is_empty()});
            if let Some(bytes) = report.selection.preview(&mut out, selected) {
                println!(
                    "Estimated reclaimable: {bytes} bytes. Verify actual free space after collection."
                );
            } else {
                println!("Estimated reclaimable: unknown");
            }
        }
        if let Some(goal) = &recovery {
            println!(
                "One-time free space goal {:.1} MiB, initially short {:.1} MiB. Idle recent caches are eligible.",
                goal.target as f64 / MIB as f64,
                goal.deficit() as f64 / MIB as f64
            );
        }
        for item in external {
            if let Some(bytes) = item["bytes"].as_u64() {
                println!(
                    "unmanaged      {:8.1} MiB        {}",
                    bytes as f64 / MIB as f64,
                    item["path"]
                );
            } else {
                eprintln!("rba: cannot measure {} ({})", item["path"], item["error"])
            }
        }
        for issue in &report.errors {
            eprintln!(
                "rba: incomplete measurement or collection at {} ({})",
                issue["path"], issue["error"]
            )
        }
        if let Some(free) = available {
            println!(
                "Available: {:.1} MiB, minimum: {} MiB, deficit: {} bytes",
                free as f64 / MIB as f64,
                policy.reserve / MIB,
                policy.reserve.saturating_sub(free)
            );
        } else {
            println!("Available: unknown")
        }
        println!(
            "Policy: {} | interrupted: {} bytes | remaining over budget: {excess} bytes",
            if policy.strict { "strict" } else { "normal" },
            report.interrupted
        );
        println!(
            "Managed bytes: {}, selected: {selected}, budget: {}",
            report.total, policy.budget
        );
    }
    if mode.write() && !report.errors.is_empty() {
        return Err("incomplete collection".into());
    }
    if mode.write() && aggressive && met != Some(true) {
        return Err("free-space goal not confirmed. Inspect 'rba storage --json' and busy caches before retrying".into());
    }
    Ok(())
}
