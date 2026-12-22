mod alerts;
pub(crate) mod dashboard;
mod doctor;
pub use doctor::doctor;
mod gc;
mod locks;
mod manifest;
pub(crate) mod observe;
#[cfg(unix)]
pub(crate) mod pool;
#[cfg(unix)]
pub(crate) mod reservation;
mod space;
mod storage;
pub(crate) use alerts::hint as disk_hint;

use crate::{
    Result,
    layout::{self, Layout, Probe, key},
    share, trace,
};
pub use gc::report;
use std::{
    env,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, SystemTime},
};
use storage::Policy;
pub use storage::configure;

const DAY: u64 = 86_400;
const MIB: u64 = 1 << 20;
const GIB: u64 = 1024 * MIB;

pub fn root() -> Result<PathBuf> {
    let dir = env::var_os("RBA_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("XDG_CACHE_HOME").map(|v| PathBuf::from(v).join("rba")))
        .or_else(|| env::var_os("HOME").map(|v| PathBuf::from(v).join(".cache/rba")))
        .ok_or("no cache home")?;
    if !dir.is_absolute() {
        return Err("cache path must be absolute".into());
    }
    Ok(dir.join("v1"))
}

fn real_dir(dir: &Path) -> bool {
    dir.symlink_metadata().is_ok_and(|meta| meta.is_dir())
}

// Cargo can leave final artifacts in target/ even with a separate build-dir.
// Look for evidence of native intermediates, not just the target directory.
// A positive result only opts out of redirection. Nothing here authorizes GC.
fn has_native_build(workspace: &Path, args: &[&str]) -> bool {
    let target = workspace.join("target");
    // Even cargo metadata can create target/.rustc_info.json on a clean tree.
    fn artifacts(dir: &Path) -> bool {
        dir.join(".cargo-build-lock").is_file()
            || dir.join("deps").is_dir()
            || dir.join("incremental").is_dir()
    }
    if artifacts(&target.join("debug")) || artifacts(&target.join("release")) {
        return true;
    }
    // Probe only requested profiles and triples. Never walk the target tree
    // or interpret flags intended for the binary/test harness after '--'.
    let options = args.split(|s| *s == "--").next().unwrap_or_default();
    let values = |flag: &'static str| {
        options.iter().enumerate().filter_map(move |(i, arg)| {
            if *arg == flag {
                options.get(i + 1).copied()
            } else {
                arg.strip_prefix(flag)?.strip_prefix('=')
            }
        })
    };
    let simple = |s: &str| {
        !matches!(s, "" | "." | "..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
    };
    let profile = values("--profile")
        .find(|s| simple(s) && !matches!(*s, "test" | "dev" | "release" | "bench"));
    if profile.is_some_and(|name| artifacts(&target.join(name))) {
        return true;
    }
    let configured = env::var("CARGO_BUILD_TARGET").ok();
    let mut explicit = values("--target").peekable();
    let fallback = if explicit.peek().is_none() {
        configured.as_deref()
    } else {
        None
    };
    explicit.chain(fallback).any(|triple| {
        let Some(triple) = Path::new(triple)
            .file_name()
            .and_then(|v| v.to_str())
            .map(|v| v.strip_suffix(".json").unwrap_or(v))
            .filter(|s| simple(s))
        else {
            return false;
        };
        let dir = target.join(triple);
        artifacts(&dir.join("debug"))
            || artifacts(&dir.join("release"))
            || profile.is_some_and(|p| artifacts(&dir.join(p)))
    })
}

pub(crate) fn open_owner(dir: &Path) -> Result<(File, String)> {
    let path = dir.join("workspace");
    if !real_dir(dir) || !path.symlink_metadata()?.is_file() {
        return Err("invalid cache directory".into());
    }
    let mut file = File::options().read(true).write(true).open(&path)?;
    let mut owner = String::new();
    Read::by_ref(&mut file)
        .take(16 * 1024)
        .read_to_string(&mut owner)?;
    let path = owner
        .strip_prefix(share::PREFIX)
        .or_else(|| layout::workspace(&owner))
        .ok_or("invalid owner")?;
    if !Path::new(path).is_absolute() || dir.file_name().unwrap() != key(&owner).as_str() {
        return Err("unrecognized owner".into());
    }
    Ok((file, owner))
}

fn slot(base: &Path, identity: &str) -> Result<(PathBuf, File)> {
    let dir = base.join(key(identity));
    if !real_dir(&dir) {
        // Concurrent clients must never observe a partially written owner.
        let tmp = base.join(format!(".init-{}", std::process::id()));
        fs::create_dir(&tmp)?;
        let marker = tmp.join("workspace");
        if let Err(e) = fs::write(&marker, identity).and_then(|_| fs::rename(&tmp, &dir)) {
            let _ = fs::remove_file(&marker);
            let _ = fs::remove_dir(&tmp);
            if !real_dir(&dir) {
                return Err(e.into());
            }
        }
    }
    let (file, owner) = open_owner(&dir)?;
    if owner != identity {
        return Err("cache key collision".into());
    }
    file.lock_shared()?;
    Ok((dir, file))
}

fn trusted_slot(
    base: &Path,
    layout: &Layout,
    private: &Path,
    probe: &Probe,
    workspace: &str,
    clippy: bool,
) -> Result<(PathBuf, File, Option<PathBuf>)> {
    let pool = match share::select(base, layout, private, probe, workspace, clippy, true)? {
        share::Selection::Shared(pool) => pool,
        share::Selection::Isolated { owner, reason } => {
            let (dir, file) = slot(base, &owner)?;
            trace(format_args!("using private builds ({reason})"));
            return Ok((dir, file, None));
        }
    };
    let (dir, file) = slot(base, &pool.owner)?;
    pool.bind(&dir, true)?;
    trace(format_args!("using {}", pool.owner));
    Ok((dir, file, Some(pool.wrapper)))
}

// Add a matching grace period to all expiry checks to protect recent builds.
const TOUCH: Duration = Duration::from_secs(3600);

fn auto_enabled() -> bool {
    env::var("RBA_AUTO_GC").as_deref() != Ok("0")
}

pub struct Lease {
    policy: Policy,
    managed: bool,
    owner: File,
    touched: SystemTime,
    base: PathBuf,
}

impl Lease {
    // Run strict maintenance only after the child is known to have exited.
    // An early error while forwarding output must never evict a live build.
    pub fn finish(self) {
        // Keep long builds protected after completion, but do not issue a
        // timestamp write on each iteration of a tight edit/check loop.
        if self.touched.elapsed().unwrap_or_default() >= TOUCH {
            let _ = self.owner.set_modified(SystemTime::now());
        }
        if !auto_enabled() {
            return;
        }
        if self.policy.strict {
            if !self.managed {
                return;
            }
            // The last overlapping command also checks the budget. Never
            // wait for the collector while holding a workspace lock.
            if let Err(err) = self
                .owner
                .unlock()
                .map_err(Into::into)
                .and_then(|_| gc::enforce(&self.base, self.policy))
            {
                eprintln!("rba: storage check incomplete ({err})");
            }
        } else if let Err(e) = schedule(&self.base) {
            trace(format_args!("automatic GC skipped ({e})"));
        }
    }
}

pub fn prepare(
    command: &mut Command,
    args: &[&str],
    known: Option<Layout>,
) -> Result<Option<Lease>> {
    if explicit_location() {
        return Ok(None);
    }
    let private_manifest = !crate::manageable(args);
    let known = if private_manifest {
        if !manifest::enabled() {
            return Ok(None);
        }
        match manifest::resolve(args, &mut serde_json::Value::Null) {
            Ok(layout) => Some(layout),
            Err(reason) => {
                trace(format_args!("native Cargo ({reason})"));
                return Ok(None);
            }
        }
    } else {
        known
    };
    let fallback = |err| {
        trace(format_args!("using original Cargo paths ({err})"));
        Ok(None)
    };
    let base = match root() {
        Ok(base) => base,
        Err(err)
            if ["RBA_STRICT", "RBA_MIN_FREE_MIB"]
                .iter()
                .any(|name| env::var(name).is_ok_and(|value| value != "0")) =>
        {
            return Err(err);
        }
        Err(err) => return fallback(err),
    };
    let policy = Policy::load(&base)?;
    let guarded = policy.strict || policy.reserve > 0;
    let result = route(command, args, known, base, policy, private_manifest);
    if guarded {
        result
    } else {
        result.or_else(fallback)
    }
}

fn explicit_location() -> bool {
    [
        "CARGO_BUILD_BUILD_DIR",
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_TARGET_DIR",
    ]
    .iter()
    .any(|v| env::var_os(v).is_some())
}

fn route(
    command: &mut Command,
    args: &[&str],
    known: Option<Layout>,
    base: PathBuf,
    policy: Policy,
    private_manifest: bool,
) -> Result<Option<Lease>> {
    let probe = if private_manifest { None } else { Probe::new() };
    let cached = probe.as_ref().and_then(|p| p.lookup(&base));
    let cached = cached.filter(|hint| known.as_ref().is_none_or(|plan| hint.covers(plan)));
    let miss = cached.is_none();
    let mut layout = match cached.or(known) {
        Some(info) => info,
        None => Layout::query()?,
    };
    if !layout.standard {
        return Ok(None);
    }
    layout.complete()?;
    let workspace = layout.owner()?;
    // Respect existing native intermediates on a different volume. Check
    // before creating a slot, even for the first managed build on a full disk.
    let native = (policy.reserve > 0).then(|| has_native_build(&layout.root, args));
    if let Some(has_native) = native
        && (!has_native || real_dir(&base.join(key(&workspace)).join("build")))
    {
        policy.check(&base)?;
    }
    if !real_dir(&base) {
        fs::create_dir_all(&base)?;
        if !real_dir(&base) {
            return Err("invalid cache root".into());
        }
    }
    let (private, private_file) = slot(&base, &workspace)?;
    let existing = real_dir(&private.join("build"));
    let managed = existing || !native.unwrap_or_else(|| has_native_build(&layout.root, args));
    let selected = if !existing
        && managed
        && let Some(probe) = &probe
        && !probe.configured
    {
        trusted_slot(
            &base,
            &layout,
            &private,
            probe,
            &workspace,
            args.first() == Some(&"clippy"),
        )
        .map(Some)
        .unwrap_or_else(|err| {
            trace(format_args!("using private builds ({err})"));
            None
        })
    } else {
        None
    };
    let (dir, file, wrapper) = selected.unwrap_or((private, private_file, None));
    let mut touched = file.metadata()?.modified()?;
    if touched.elapsed().unwrap_or_default() >= TOUCH {
        touched = SystemTime::now();
        file.set_modified(touched)?;
    }
    let build = dir.join("build");
    if managed && !real_dir(&build) {
        fs::create_dir_all(&build)?;
        if !real_dir(&build) {
            return Err("invalid build path".into());
        }
    }
    if let Some(probe) = probe {
        if miss {
            probe.remember(&base, &layout);
        }
        if !probe.configured {
            limit_parallelism(command, args);
        }
    }
    if managed {
        gc::invalidate(&dir)?;
        // Inheriting the build directory would allow a nested plain cargo
        // clean to wipe the entire pool. Scope overrides to this invocation.
        let build = cargo_config("build-dir", &build)?;
        let wrapper = wrapper
            .as_deref()
            .map(|p| cargo_config("rustc-workspace-wrapper", p))
            .transpose()?;
        command.arg("--config").arg(build);
        if let Some(wrapper) = wrapper {
            command.arg("--config").arg(wrapper);
        }
    } else {
        trace(format_args!("reusing existing Cargo target (unmanaged)"));
    }
    Ok(Some(Lease {
        policy,
        managed,
        owner: file,
        touched,
        base,
    }))
}

fn cargo_config(key: &str, value: &Path) -> Result<String> {
    // JSON strings use TOML-compatible basic string escapes for paths.
    let path = value.to_str().ok_or("invalid cache path")?;
    let value = serde_json::to_string(path)?.replace('\u{7f}', "\\u007f");
    Ok(format!("build.{key}={value}"))
}

// Never override an explicit job count, Cargo configuration or parent jobserver.
fn limit_parallelism(cmd: &mut Command, args: &[&str]) {
    if ["CARGO_BUILD_JOBS", "CARGO_MAKEFLAGS", "MAKEFLAGS"]
        .iter()
        .any(|v| env::var_os(v).is_some())
        || args.iter().take_while(|&&a| a != "--").any(|a| {
            a.starts_with("--jobs")
                || (a.starts_with('-') && !a.starts_with("--") && a.contains('j'))
        })
    {
        return;
    }
    let jobs = match env::var("RBA_JOBS") {
        Ok(v) => v.parse::<usize>().unwrap_or_default(),
        Err(_) => 2,
    };
    if jobs == 0 {
        return;
    }
    let count = jobs
        .min(std::thread::available_parallelism().map_or(1, usize::from))
        .to_string();
    cmd.env("CARGO_BUILD_JOBS", &count);
    if args.first() == Some(&"test")
        && env::var_os("RUST_TEST_THREADS").is_none()
        && !args.iter().any(|a| a.starts_with("--test-threads"))
    {
        cmd.env("RUST_TEST_THREADS", &count);
    }
}

fn due(meta: &fs::Metadata) -> io::Result<bool> {
    Ok(meta.is_file() && meta.modified()?.elapsed().unwrap_or_default().as_secs() >= DAY)
}

// The common path takes a single stat. Maintenance never inherits the
// calling terminal or holds up delivery of Cargo output to the agent.
fn schedule(base: &Path) -> Result<()> {
    let path = base.join("last-gc");
    match path.symlink_metadata() {
        Ok(meta) if due(&meta)? => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            File::create_new(path)?;
            return Ok(());
        }
        Ok(_) => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    // Invalid per-command limits must not consume the daily attempt or
    // create a failing helper process on every build.
    Policy::load(base)?;
    let mut task = Command::new(env::current_exe()?);
    // Short-lived command runners can close the foreground process group
    // as soon as Cargo exits. Keep this one-shot collector independent.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        task.process_group(0);
    }
    task.args(["gc", "--auto"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

pub fn automatic() -> Result<()> {
    let base = root()?;
    let path = base.join("last-gc");
    if env::var("RBA_AUTO_GC").as_deref() == Ok("0")
        || !real_dir(&base)
        || !path.symlink_metadata()?.is_file()
    {
        return Ok(());
    }
    let file = File::options().write(true).open(path)?;
    if file.try_lock().is_err() || !due(&file.metadata()?)? {
        return Ok(());
    }
    // The lock serializes workers. A worker interrupted mid-scan must leave
    // the previous timestamp in place so the next command can retry.
    gc::daily(&base, Policy::load(&base)?)?;
    file.set_modified(SystemTime::now())?;
    Ok(())
}
