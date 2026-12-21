//! Explicit command wrappers. Keep diagnostics off the child's stdout and
//! inspect only filesystem counters, never the contents of a build tree.
use super::{MIB, Policy, space};
use crate::Result;
use serde_json::{Value, json};
use std::{
    env,
    ffi::OsString,
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    time::{Duration, Instant},
};

const HELP: &str = "rba observe [options] -- COMMAND [ARGS...]
rba guard --peak-mib N [--wait-secs N] [options] -- COMMAND [ARGS...]
rba guard --peak-mib N [--temp-peak-mib N] --dry-run [--json]
Options: --apps (detect existing local outputs), --path DIR (repeatable),
         --interval-ms 100..60000 (default 1000),
         --min-free-mib N, --json (events on stderr, child stdout untouched).
         --events-file FILE writes only RBA JSON lines to a new file.
Guard reserves a peak per filesystem. --temp-peak-mib sets the peak for a
separate temporary disk. A shared disk uses the larger of the two peaks.
Dry run prints an advisory snapshot on stdout without reserving or running.
Observe only samples. Neither wrapper runs GC or rewrites the child command.";

enum Events {
    Human,
    Stderr,
    Dedicated(File),
    Failed,
}

impl Events {
    fn open(path: Option<&Path>, json: bool) -> Result<Self> {
        let Some(path) = path else {
            return Ok(if json { Self::Stderr } else { Self::Human });
        };
        // Create exclusively, with no inherited writer and no truncation of
        // another run's stream. A failed open must precede admission/spawn.
        let mut options = File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        Ok(Self::Dedicated(options.open(path).map_err(|err| {
            format!("cannot create events file {path:?} ({err})")
        })?))
    }

    fn emit(&mut self, event: Value) {
        let mut line = event.to_string();
        line.push('\n');
        let result = match self {
            Self::Stderr => std::io::stderr().lock().write_all(line.as_bytes()),
            Self::Dedicated(file) => file.write_all(line.as_bytes()),
            Self::Failed | Self::Human => return,
        };
        if let Err(error) = result {
            // A full disk must not interrupt the foreground build or replace
            // its exit status. Never mix subsequent events into child logs.
            *self = Self::Failed;
            let _ = writeln!(std::io::stderr(), "rba: event output incomplete ({error})");
        }
    }
}

#[derive(Default)]
struct Samples {
    count: u64,
    missing: u64,
    start: Option<u64>,
    minimum: Option<u64>,
    end: Option<u64>,
    low: bool,
}

impl Samples {
    fn add(&mut self, free: Option<u64>, threshold: u64) -> bool {
        if self.count == 0 {
            self.start = free;
        }
        self.count += 1;
        self.end = free;
        let Some(n) = free else {
            self.missing += 1;
            return false;
        };
        self.minimum = Some(self.minimum.map_or(n, |m| m.min(n)));
        let was_low = std::mem::replace(&mut self.low, n < threshold);
        self.low != was_low
    }
    fn drop_bytes(&self) -> Option<u64> {
        Some(self.start?.saturating_sub(self.minimum?))
    }
}

pub(super) struct Volume {
    pub(super) device: Option<u64>,
    pub(super) path: PathBuf,
    pub(super) floor: u64,
    pub(super) roles: Vec<&'static str>,
    pub(super) peak: Option<u64>,
    samples: Samples,
    error: Option<String>,
}

fn volumes(base: &Path, extra: &[PathBuf], floor: u64, reserve: u64) -> Result<Vec<Volume>> {
    let cwd = env::current_dir()?;
    let mut paths = space::locations(base, &cwd);
    paths.extend(extra.iter().map(|p| ("extra", cwd.join(p))));
    let mut result: Vec<Volume> = Vec::new();
    for (role, path) in paths {
        let device = space::device(&path);
        if device.is_some()
            && let Some(v) = result.iter_mut().find(|v| v.device == device)
        {
            if !v.roles.contains(&role) {
                v.roles.push(role);
            }
            continue;
        }
        result.push(Volume {
            device,
            path,
            roles: vec![role],
            peak: None,
            floor: if role == "cache" {
                floor.max(reserve)
            } else {
                floor
            },
            samples: Samples::default(),
            error: None,
        });
    }
    Ok(result)
}

impl Volume {
    fn sample(&mut self, events: &mut Events) {
        let (free, threshold) = match space::stats(&self.path) {
            Ok(s) if s.total_space() > 0 => (
                Some(s.available_space()),
                if self.floor > 0 {
                    self.floor
                } else {
                    space::goal(s.total_space(), 0)
                },
            ),
            result => {
                self.error = Some(
                    result
                        .err()
                        .map_or("unknown filesystem capacity".into(), |e| e.to_string()),
                );
                (None, 0)
            }
        };
        if self.samples.add(free, threshold) {
            let state = if self.samples.low { "low" } else { "recovered" };
            if !matches!(events, Events::Human) {
                events.emit(
                    json!({"event":"rba.disk_pressure","state":state,"path":self.path.to_string_lossy(),
                    "available_bytes":free,"threshold_bytes":threshold})
                );
            } else {
                eprintln!("rba: disk {state} at {:?}", self.path);
            }
        }
    }
    fn summary(&self) -> Value {
        let s = &self.samples;
        json!({"path":self.path.to_string_lossy(),"roles":self.roles,"samples":s.count,
            "missing_samples":s.missing,"complete":s.missing==0,"error":self.error,
            "start_bytes":s.start,"min_bytes":s.minimum,"end_bytes":s.end,
            "max_drop_bytes":s.drop_bytes(),"min_free_bytes":self.floor,"peak_bytes":self.peak})
    }
}

pub(crate) fn run(guard: bool, args: &[OsString]) -> Result<i32> {
    if matches!(args,[help] if help=="-h" || help=="--help") {
        println!("{HELP}");
        return Ok(0);
    }
    let sep = args.iter().position(|s| s == "--").unwrap_or(args.len());
    let mut paths = Vec::new();
    let mut apps = false;
    let mut event_path = None;
    let (mut peak, mut floor, mut wait, mut interval) = (None, None, None, None);
    let (mut json, mut dry_run, mut temp_peak) = (false, false, None);
    let command = args.get(sep + 1..);
    let mut args = args[..sep].iter();
    while let Some(arg) = args.next() {
        let mut number =
            || -> Result<u64> { Ok(args.next().and_then(|s| s.to_str()).ok_or(HELP)?.parse()?) };
        let mib = |n: u64| n.checked_mul(MIB).ok_or("MiB value too large");
        match arg.to_str() {
            Some("--path") if paths.len() < 32 => paths.push(PathBuf::from(
                args.next().filter(|s| !s.is_empty()).ok_or(HELP)?,
            )),
            Some("--json") if !json => json = true,
            Some("--events-file") if event_path.is_none() => {
                event_path = Some(Path::new(
                    args.next().filter(|s| !s.is_empty()).ok_or(HELP)?,
                ));
            }
            Some("--apps") if !apps => apps = true,
            Some("--dry-run") if guard && !dry_run => dry_run = true,
            Some("--temp-peak-mib") if guard && temp_peak.is_none() => {
                temp_peak = Some(mib(number()?)?)
            }
            Some("--interval-ms") if interval.is_none() => interval = Some(number()?),
            Some("--min-free-mib") if floor.is_none() => floor = Some(mib(number()?)?),
            Some("--peak-mib") if guard && peak.is_none() => peak = Some(mib(number()?)?),
            Some("--wait-secs") if guard && wait.is_none() => wait = Some(number()?),
            _ => return Err(HELP.into()),
        }
    }
    let interval = interval.unwrap_or(1000);
    if !(100..=60000).contains(&interval)
        || guard && peak.unwrap_or_default() == 0
        || temp_peak == Some(0)
        || dry_run && (wait.is_some() || event_path.is_some())
        || !dry_run && command.is_none_or(|c| c.is_empty() || c[0].is_empty())
    {
        return Err(HELP.into());
    }
    let base = super::root()?;
    let policy = Policy::load(&base)?;
    let mut events = Events::open(event_path, json)?;
    let json = json || event_path.is_some();
    let discovery = apps.then(crate::apps::Discovery::scan).transpose()?;
    if let Some(scan) = &discovery {
        paths.extend(scan.outputs.iter().cloned());
        if guard && !scan.complete() {
            if json {
                let reason =
                    "incomplete app discovery. Supply explicit --path options instead of --apps";
                if dry_run {
                    println!(
                        "{}",
                        json!({"mode":"preview","complete":false,"can_start":null,"reason":reason,"discovery":scan.summary(),"volumes":[]})
                    );
                } else {
                    events.emit(
                        json!({"event":"rba.guard_refused","started":false,"exit_code":2,"reason":reason,"discovery":scan.summary()})
                    );
                }
                return Ok(2);
            }
            return Err("incomplete app discovery, use explicit --path options".into());
        }
    }
    let mut volumes = volumes(&base, &paths, floor.unwrap_or(0), policy.reserve)?;
    if let Some(main) = peak {
        for v in &mut volumes {
            v.peak = Some(
                v.roles
                    .iter()
                    .map(|role| {
                        if *role == "temp" {
                            temp_peak.unwrap_or(main)
                        } else {
                            main
                        }
                    })
                    .max()
                    .unwrap_or(main),
            );
        }
    }
    #[cfg(not(unix))]
    if guard {
        return Err("guard requires Unix filesystem identity and locking".into());
    }
    #[cfg(unix)]
    if dry_run {
        return super::reservation::preview(
            &base,
            &volumes,
            json,
            discovery.as_ref().map(|s| s.summary()),
        );
    }
    let (program, argv) = command.and_then(|c| c.split_first()).ok_or(HELP)?;
    let mut cmd = Command::new(program);
    cmd.args(argv);
    let start = Instant::now();
    #[cfg(unix)]
    let _lease = if let Some(peak) = peak {
        match super::reservation::acquire(
            &base,
            &volumes,
            Duration::from_secs(wait.unwrap_or(0)),
            &mut cmd,
        ) {
            Ok(lease) => lease,
            Err(error) if json => {
                events.emit(
                    json!({"event":"rba.guard_refused","started":false,"exit_code":2,
                    "peak_bytes":peak,"wait_ms":start.elapsed().as_millis(),"reason":error.to_string()})
                );
                return Ok(2);
            }
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let waited = start.elapsed();
    let mut sample = || {
        for volume in &mut volumes {
            volume.sample(&mut events);
        }
    };
    sample();
    let status = wait_for(&mut cmd, Duration::from_millis(interval), &mut sample)?;
    sample();
    let code = crate::exit_code(status);
    if json {
        events.emit(
            json!({"event":"rba.disk_summary","exit_code":code,"peak_bytes":peak,
            "wait_ms":waited.as_millis(),"complete":volumes.iter().all(|v|v.samples.missing==0) && discovery.as_ref().is_none_or(|d|d.complete()),
            "discovery":discovery.as_ref().map(|d|d.summary()),
            "volumes":volumes.iter().map(Volume::summary).collect::<Vec<_>>() })
        );
    } else {
        for v in volumes {
            let s = &v.samples;
            let mib = |n: Option<u64>| {
                n.map(|n| format!("{:.1}", n as f64 / MIB as f64))
                    .unwrap_or_else(|| "?".into())
            };
            eprintln!(
                "rba: {:?} free MiB start {} min {} end {} drop {} ({} missing)",
                v.path,
                mib(s.start),
                mib(s.minimum),
                mib(s.end),
                mib(s.drop_bytes()),
                s.missing
            );
        }
    }
    Ok(code)
}

// A self-pipe wakes the sampler immediately on child exit or cancellation.
// Only the parent loop signals an unreaped child, so a recycled PID is safe.
#[cfg(unix)]
fn wait_for(
    cmd: &mut Command,
    interval: Duration,
    sample: &mut impl FnMut(),
) -> Result<ExitStatus> {
    use std::{
        io::{self, Read},
        os::{fd::AsRawFd, unix::net::UnixStream},
        sync::atomic::{AtomicI32, Ordering},
    };
    static WAKE: AtomicI32 = AtomicI32::new(-1);
    extern "C" fn wake(signal: libc::c_int) {
        let fd = WAKE.load(Ordering::Relaxed);
        let byte = signal as u8;
        // SAFETY: write is async-signal-safe. The socket is nonblocking and
        // lives for the duration of this one-command CLI process.
        unsafe {
            libc::write(fd, (&byte as *const u8).cast(), 1);
        }
    }
    let (mut read, write) = UnixStream::pair()?;
    write.set_nonblocking(true)?;
    WAKE.store(write.as_raw_fd(), Ordering::Relaxed);
    for signal in [
        libc::SIGCHLD,
        libc::SIGINT,
        libc::SIGTERM,
        libc::SIGHUP,
        libc::SIGQUIT,
    ] {
        // SAFETY: wake has the C signal-handler ABI. The child resets caught
        // handlers on exec. No shell or process group changes are involved.
        if unsafe { libc::signal(signal, wake as *const () as libc::sighandler_t) } == libc::SIG_ERR
        {
            return Err(io::Error::last_os_error().into());
        }
    }
    let mut child = cmd.spawn()?;
    let result = wait_loop(&mut child, interval, sample, |child, delay| {
        read.set_read_timeout(Some(delay))?;
        let mut buf = [0; 32];
        match read.read(&mut buf) {
            Ok(n) => {
                for signal in &buf[..n] {
                    if i32::from(*signal) != libc::SIGCHLD {
                        // SAFETY: this process owns the Child and has not reaped it.
                        unsafe {
                            libc::kill(child.id() as libc::pid_t, i32::from(*signal));
                        }
                    }
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                ) => {}
            Err(e) => return Err(e),
        }
        Ok(())
    });
    WAKE.store(-1, Ordering::Relaxed);
    Ok(result?)
}

fn wait_loop(
    child: &mut Child,
    interval: Duration,
    sample: &mut impl FnMut(),
    mut pause: impl FnMut(&Child, Duration) -> std::io::Result<()>,
) -> std::io::Result<ExitStatus> {
    let mut next = Instant::now() + interval;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        let delay = next.saturating_duration_since(Instant::now());
        if delay.is_zero() {
            sample();
            next = Instant::now() + interval;
        } else if let Err(err) = pause(child, delay) {
            eprintln!("rba: sampling stopped ({err})");
            return child.wait();
        }
    }
}

#[cfg(not(unix))]
fn wait_for(
    cmd: &mut Command,
    interval: Duration,
    sample: &mut impl FnMut(),
) -> Result<ExitStatus> {
    Ok(wait_loop(
        &mut cmd.spawn()?,
        interval,
        sample,
        |_, delay| {
            std::thread::sleep(delay.min(Duration::from_millis(20)));
            Ok(())
        },
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn captures_decline_recovery_and_missing_readings() {
        let mut s = Samples::default();
        assert!(!s.add(Some(10), 4));
        assert!(s.add(Some(3), 4));
        assert!(!s.add(Some(3), 4));
        assert!(s.add(Some(9), 4));
        assert_eq!(
            (s.start, s.minimum, s.end, s.drop_bytes()),
            (Some(10), Some(3), Some(9), Some(7))
        );
        assert!(!s.add(None, 4));
        assert_eq!(s.missing, 1);
        assert_eq!(s.end, None);
    }
}
