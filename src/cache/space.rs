//! Shared point-in-time readings for the lightweight hook and explicit CLI diagnostics.
use super::{GIB, MIB, Policy, auto_enabled};
use crate::Result;
use serde_json::{Value, json};
use std::{
    env, io,
    path::{Path, PathBuf},
};

fn existing(path: &Path) -> io::Result<&Path> {
    for dir in path.ancestors() {
        if dir.try_exists()? {
            return Ok(dir);
        }
    }
    Err(io::Error::other("no parent filesystem"))
}

pub(super) fn stats(path: &Path) -> io::Result<fs2::FsStats> {
    fs2::statvfs(existing(path)?)
}

// Some blocks may be reserved by the filesystem and unavailable to this user.
pub(super) fn capacity(stats: &fs2::FsStats) -> u64 {
    stats
        .total_space()
        .saturating_sub(stats.free_space().saturating_sub(stats.available_space()))
}

// These thresholds are advisory. Only a configured reserve can block a build.
pub(super) fn goal(total: u64, reserve: u64) -> u64 {
    reserve.max((total / 10).min(4 * GIB))
}

// Warn earlier on small volumes. Leave time to finish a build before
// reaching an explicit reserve on any volume. This does not change GC.
fn watch_at(total: u64, reserve: u64) -> u64 {
    let small = if total <= 64 * GIB {
        (total / 5).min(8 * GIB)
    } else {
        0
    };
    let margin = if reserve > 0 {
        reserve.saturating_add((total / 20).min(GIB))
    } else {
        0
    };
    goal(total, reserve).max(small).max(margin)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Pressure {
    Ok,
    Unknown,
    Watch,
    Low,
    Critical,
}

impl Pressure {
    fn at(total: u64, free: u64, reserve: u64) -> Self {
        if total == 0 {
            Self::Unknown
        } else if free < reserve || free < (total / 50).min(GIB) {
            Self::Critical
        } else if free < goal(total, reserve) {
            Self::Low
        } else if free < watch_at(total, reserve) {
            Self::Watch
        } else {
            Self::Ok
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Unknown => "unknown",
            Self::Watch => "watch",
            Self::Low => "low",
            Self::Critical => "critical",
        }
    }
}

#[cfg(unix)]
pub(super) fn device(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(existing(path).ok()?.metadata().ok()?.dev())
}

#[cfg(not(unix))]
pub(super) fn device(_: &Path) -> Option<u64> {
    None
}

pub(super) fn locations(base: &Path, cwd: &Path) -> Vec<(&'static str, PathBuf)> {
    let mut paths = vec![
        ("cache", base.to_owned()),
        ("project", cwd.to_owned()),
        ("temp", cwd.join(env::temp_dir())),
    ];
    if let Some(home) = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|v| PathBuf::from(v).join(".cargo")))
    {
        paths.push(("cargo_home", cwd.join(home)));
    }
    if let Some(dir) =
        env::var_os("CARGO_TARGET_DIR").or_else(|| env::var_os("CARGO_BUILD_TARGET_DIR"))
    {
        paths.push(("target", cwd.join(dir)));
    }
    if let Some(dir) = env::var_os("CARGO_BUILD_BUILD_DIR") {
        paths.push(("build", cwd.join(dir)));
    }
    paths
}

pub(super) struct Reading {
    role: &'static str,
    level: Pressure,
    free: Option<u64>,
    preview: bool,
}

impl Reading {
    pub(super) fn alert(&self) -> bool {
        self.level >= Pressure::Watch
    }
    pub(super) fn healthy(&self) -> bool {
        self.level == Pressure::Ok
    }
    pub(super) fn signature(&self) -> String {
        format!("{}-{}-{}", self.level.name(), self.role, self.preview)
    }
    pub(super) fn message(&self) -> String {
        let free = self
            .free
            .map(|n| format!(" {} MiB free", n / MIB))
            .unwrap_or_default();
        let action = if self.preview {
            " Preview 'rba gc --aggressive --json'."
        } else if self.level == Pressure::Watch {
            " Avoid optional parallel builds."
        } else {
            ""
        };
        format!(
            "Disk {} ({}{free}). Refresh 'rba storage --json'.{action}",
            self.level.name(),
            self.role
        )
    }
}

// Do not build JSON, look up device IDs or scan directories for each tool.
pub(super) fn current(base: &Path, cwd: &Path) -> Result<Reading> {
    Ok(measure(base, cwd, Policy::load(base)?, None))
}

fn measure(base: &Path, cwd: &Path, policy: Policy, details: Option<&mut Value>) -> Reading {
    measure_with(base, cwd, policy, details, |path| {
        stats(path)
            .ok()
            .map(|s| (s.total_space(), s.available_space(), capacity(&s)))
    })
}

fn measure_with(
    base: &Path,
    cwd: &Path,
    policy: Policy,
    mut details: Option<&mut Value>,
    read: impl Fn(&Path) -> Option<(u64, u64, u64)>,
) -> Reading {
    let cache_device = details.as_ref().and_then(|_| device(base));
    let mut worst = Reading {
        role: "cache",
        level: Pressure::Ok,
        free: None,
        preview: false,
    };
    for (role, path) in locations(base, cwd) {
        let reserve = if role == "cache" { policy.reserve } else { 0 };
        let reading = read(&path);
        let available = reading.map(|(_, free, _)| free);
        let total = reading.map(|(total, _, _)| total);
        let pressure = match (total, available) {
            (Some(n), Some(free)) => Pressure::at(n, free, reserve),
            _ => Pressure::Unknown,
        };
        // A more urgent alert on a different volume supersedes the cache
        // preview. Cleaning the cache cannot fix a full temporary volume.
        if role == "cache" || pressure > worst.level {
            worst = Reading {
                role,
                level: pressure,
                free: available,
                preview: role == "cache"
                    && pressure >= Pressure::Low
                    && reading.is_some_and(|(total, _, usable)| goal(total, reserve) < usable),
            };
        }
        if let Some(readings) = details.as_deref_mut() {
            let same = if role == "cache" {
                Some(true)
            } else {
                cache_device.zip(device(&path)).map(|(a, b)| a == b)
            };
            readings[role] = json!({
                "path":path.to_string_lossy(),"available_bytes":available,"total_bytes":total,
                "pressure":pressure.name(),"same_filesystem_as_cache":same,
                "advisory_free_bytes":total.map(|n|goal(n,reserve)),
                "watch_below_bytes":total.map(|n|watch_at(n,reserve)),
            });
        }
    }
    worst
}

pub(super) fn snapshot(base: &Path, cwd: &Path) -> Result<Value> {
    let policy = Policy::load(base)?;
    let mut readings = json!({});
    let worst = measure(base, cwd, policy, Some(&mut readings));
    let complete = readings
        .as_object()
        .unwrap()
        .values()
        .all(|v| v["pressure"] != "unknown");
    let available = readings["cache"]["available_bytes"].as_u64();
    let preview = worst
        .preview
        .then_some(["rba", "gc", "--aggressive", "--json"]);
    Ok(json!({
        "pressure":worst.level.name(),"complete":complete,"locations":readings,
        "alerts":super::alerts::mode(base)?,
        "strict":policy.strict,"budget_bytes":policy.budget,"automatic":auto_enabled(),
        "min_free_bytes":policy.reserve,"free_deficit_bytes":available.map(|n|policy.reserve.saturating_sub(n)),
        "preview_command":preview
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thresholds_scale_down_and_never_relax_an_explicit_reserve() {
        assert_eq!(goal(1000 * GIB, 0), 4 * GIB);
        assert_eq!(goal(1000 * MIB, 0), 100 * MIB);
        assert_eq!(goal(1000 * MIB, 50 * MIB), 100 * MIB);
        assert_eq!(goal(1000 * MIB, 150 * MIB), 150 * MIB);
        assert_eq!(Pressure::at(1000 * MIB, 20 * MIB, 0), Pressure::Low);
        assert_eq!(Pressure::at(1000 * MIB, 19 * MIB, 0), Pressure::Critical);
        assert_eq!(Pressure::at(1000 * MIB, 100 * MIB, 0), Pressure::Watch);
        assert_eq!(Pressure::at(1000 * MIB, 200 * MIB, 0), Pressure::Ok);
        assert_eq!(Pressure::at(32 * GIB, 5 * GIB, 0), Pressure::Watch);
        assert_eq!(Pressure::at(900 * GIB, 5 * GIB, 0), Pressure::Ok);
        assert_eq!(Pressure::at(900 * GIB, 5 * GIB, 5 * GIB), Pressure::Watch);
        assert_eq!(Pressure::at(900 * GIB, 3 * GIB, 0), Pressure::Low);
        assert_eq!(
            Pressure::at(1000 * MIB, 100 * MIB, 101 * MIB),
            Pressure::Critical
        );
        assert_eq!(Pressure::at(0, 0, 0), Pressure::Unknown);
    }

    #[test]
    fn a_critical_project_volume_takes_priority_over_a_low_cache() {
        let cache = Path::new("cache");
        let cwd = Path::new("project");
        let policy = Policy {
            reserve: 0,
            ttl: 1,
            budget: 20 * GIB,
            strict: false,
        };
        let reading = measure_with(cache, cwd, policy, None, |path| {
            let free = if path == cache {
                3 * GIB
            } else if path == cwd {
                100 * MIB
            } else {
                20 * GIB
            };
            Some((900 * GIB, free, 900 * GIB))
        });
        assert!(reading.message().contains("critical (project"));
        assert!(!reading.preview);
        assert!(!reading.message().contains("gc --aggressive"));
    }
}
