//! Explicit command wrappers. Keep diagnostics off the child's stdout and
//! inspect only filesystem counters, never the contents of a build tree.
use super::{MIB, Policy, space};
use crate::Result;
use serde_json::{Value, json};
use std::{
    env,
    ffi::OsString,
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
         --lifecycle [--trace-id ID] adds private stage events to --events-file.
Guard: --jobs N, --memory-mib N, --exclusive KEY, --export-jobs
       --task KEY --cache-marker FILE --fingerprint ID --warm-peak-mib N
       [--margin-mib N] for an advisory volume history.
Guard reserves a peak per filesystem. --temp-peak-mib sets the peak for a
separate temporary disk. A shared disk uses the larger of the two peaks.
Dry run prints an advisory snapshot on stdout without reserving or running.
Observe only samples. Neither wrapper runs GC or rewrites the child command.";

mod events;
use events::Events;

#[derive(Default)]
pub(super) struct Options {
    pub(super) jobs: Option<u64>,
    pub(super) memory: Option<u64>,
    pub(super) exclusive: Option<String>,
    pub(super) task: Option<String>,
    pub(super) marker: Option<PathBuf>,
    pub(super) fingerprint: Option<String>,
    pub(super) warm: Option<u64>,
    pub(super) cold: Option<u64>,
    pub(super) temp: Option<u64>,
    pub(super) margin: u64,
    lifecycle: bool,
    trace: Option<String>,
    export_jobs: bool,
}
impl Options {
    fn stage_record(&self, stage: &str, elapsed_ms: u128, resources: &Value) -> Value {
        json!({"event":format!("rba.{stage}"),"trace_id":self.trace,
             "clock":"monotonic","elapsed_ms":elapsed_ms,"resources":resources})
    }
    fn stage(&self, events: &mut Events, stage: &str, start: Instant, resources: &Value) {
        if self.lifecycle {
            events.emit(self.stage_record(stage, start.elapsed().as_millis(), resources));
        }
    }
}

fn opaque(s: Option<&OsString>) -> Result<String> {
    let s = s.and_then(|a| a.to_str()).ok_or(HELP)?;
    if s.is_empty()
        || s.len() > 128
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
    {
        return Err("expected a short opaque identifier".into());
    }
    Ok(s.to_owned())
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
    #[cfg(unix)]
    pub(super) fn drop_bytes(&self) -> Option<u64> {
        self.samples.drop_bytes()
    }
    fn sample(&mut self, events: &mut Events, opts: &Options) {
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
                    json!({"event":"rba.disk_pressure","state":state,"trace_id":opts.trace,"path":(!opts.lifecycle).then(||self.path.to_string_lossy()),
                    "available_bytes":free,"threshold_bytes":threshold})
                );
            } else {
                eprintln!("rba: disk {state} at {:?}", self.path);
            }
        }
    }
    fn summary(&self, private: bool) -> Value {
        let s = &self.samples;
        json!({"path":(!private).then(||self.path.to_string_lossy()),"roles":self.roles,"samples":s.count,
            "missing_samples":s.missing,"complete":s.missing==0,"error":self.error.as_ref().map(|e|if private{"unavailable"}else{e.as_str()}),
            "drop_minus_peak_bytes":s.drop_bytes().zip(self.peak).map(|(a,b)|i128::from(a)-i128::from(b)),
            "start_bytes":s.start,"min_bytes":s.minimum,"end_bytes":s.end,
            "max_drop_bytes":s.drop_bytes(),"min_free_bytes":self.floor,"peak_bytes":self.peak})
    }
}

pub(crate) fn run(guard: bool, args: &[OsString]) -> Result<i32> {
    if matches!(args,[help] if help=="-h" || help=="--help") {
        println!("{HELP}");
        return Ok(0);
    }
    let begin = Instant::now();
    let mut opts = Options::default();
    let mut margin = None;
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
            Some("--lifecycle") if !opts.lifecycle => opts.lifecycle = true,
            Some("--trace-id") if opts.trace.is_none() => opts.trace = Some(opaque(args.next())?),
            Some("--jobs") if guard && opts.jobs.is_none() => opts.jobs = Some(number()?),
            Some("--memory-mib") if guard && opts.memory.is_none() => opts.memory = Some(number()?),
            Some("--exclusive") if guard && opts.exclusive.is_none() => {
                opts.exclusive = Some(opaque(args.next())?)
            }
            Some("--export-jobs") if guard && !opts.export_jobs => opts.export_jobs = true,
            Some("--task") if guard && opts.task.is_none() => {
                opts.task = Some(opaque(args.next())?)
            }
            Some("--fingerprint") if guard && opts.fingerprint.is_none() => {
                opts.fingerprint = Some(opaque(args.next())?)
            }
            Some("--cache-marker") if guard && opts.marker.is_none() => {
                opts.marker = Some(PathBuf::from(
                    args.next().filter(|s| !s.is_empty()).ok_or(HELP)?,
                ))
            }
            Some("--warm-peak-mib") if guard && opts.warm.is_none() => {
                opts.warm = Some(mib(number()?)?)
            }
            Some("--margin-mib") if guard && margin.is_none() => margin = Some(mib(number()?)?),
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
    opts.cold = peak;
    opts.temp = temp_peak;
    opts.margin = margin.unwrap_or_default();
    let warm = [
        opts.task.is_some(),
        opts.marker.is_some(),
        opts.fingerprint.is_some(),
        opts.warm.is_some(),
    ];
    if warm.iter().any(|b| *b != warm[0])
        || opts.jobs == Some(0)
        || opts.memory == Some(0)
        || opts.warm == Some(0)
        || opts.warm > peak
        || (margin.is_some() && !warm[0])
        || (opts.export_jobs && opts.jobs.is_none())
        || (opts.trace.is_some() && !opts.lifecycle)
        || (opts.lifecycle && event_path.is_none())
    {
        return Err(HELP.into());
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
                    let refused = json!({"event":"rba.guard_refused","clock":"monotonic","started":false,"exit_code":2,"reason":reason,"discovery":(!opts.lifecycle).then(||scan.summary()),"child_ms":null,"trace_id":opts.trace});
                    let mut events = Events::open(event_path, json, || refused.clone())?;
                    events.emit(refused);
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
            &mut volumes,
            &opts,
            json,
            discovery.as_ref().map(|s| s.summary()),
        );
    }
    let summary = |volumes: &[Volume], code: i32, waited: Duration| {
        json!({"event":"rba.disk_summary","exit_code":code,"peak_bytes":peak,
            "wait_ms":waited.as_millis(),"complete":volumes.iter().all(|v|v.samples.missing==0) && discovery.as_ref().is_none_or(|d|d.complete()),
            "discovery":discovery.as_ref().filter(|_|!opts.lifecycle).map(|d|d.summary()),
            "volumes":volumes.iter().map(|v|v.summary(opts.lifecycle)).collect::<Vec<_>>() })
    };
    let mut events = Events::open(event_path, json, || summary(&volumes, 0, Duration::ZERO))?;
    let (program, argv) = command.and_then(|c| c.split_first()).ok_or(HELP)?;
    let mut cmd = Command::new(program);
    cmd.args(argv);
    if opts.export_jobs
        && !["CARGO_BUILD_JOBS", "CARGO_MAKEFLAGS", "MAKEFLAGS"]
            .iter()
            .any(|k| env::var_os(k).is_some())
        && !argv
            .iter()
            .filter_map(|s| s.to_str())
            .any(|s| s.starts_with("-j") || s.starts_with("--jobs"))
    {
        cmd.env("CARGO_BUILD_JOBS", opts.jobs.unwrap().to_string());
    }
    let resources = json!({"requested_jobs":opts.jobs,"requested_memory_mib":opts.memory});
    opts.stage(&mut events, "received", begin, &resources);
    let start = Instant::now();
    let preflight = start.duration_since(begin).as_millis();
    #[cfg(unix)]
    let mut resources = resources;
    #[cfg(unix)]
    let mut lease = if peak.is_some() {
        match super::reservation::acquire(
            &base,
            &mut volumes,
            Duration::from_secs(wait.unwrap_or(0)),
            &mut cmd,
            &opts,
            &mut resources,
        ) {
            Ok(lease) => lease,
            Err(error) if json => {
                let reason = if opts.lifecycle {
                    resources["blocked_by"]
                        .as_str()
                        .unwrap_or("unavailable")
                        .to_owned()
                } else {
                    error.to_string()
                };
                events.emit(json!({"event":"rba.guard_refused","clock":"monotonic","started":false,"exit_code":2,
                    "peak_bytes":peak,"wait_ms":start.elapsed().as_millis(),"reason":reason,
                    "resources":resources,"trace_id":opts.trace,"preflight_ms":preflight,"child_ms":null,
                    "total_ms":begin.elapsed().as_millis()}));
                return Ok(2);
            }
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let admitted = Instant::now();
    let waited = admitted.duration_since(start);
    opts.stage(&mut events, "admitted", begin, &resources);
    let sample = |volumes: &mut [Volume], events: &mut Events| {
        for v in volumes {
            v.sample(events, &opts);
        }
    };
    sample(&mut volumes, &mut events);
    events.check_start(|| {
        // Account for the same fields that the terminal record will carry.
        let mut projected = summary(&volumes, 0, waited);
        projected["clock"] = json!("monotonic");
        projected["resources"] = resources.clone();
        projected["trace_id"] = json!(opts.trace);
        projected["preflight_ms"] = json!(preflight);
        // Reserve timing digits for lifecycle records. Pressure events
        // during execution can still exhaust even a valid file limit.
        let ms = if opts.lifecycle { u64::MAX } else { 0 };
        for key in ["launch_ms", "child_ms", "teardown_ms", "total_ms"] {
            projected[key] = json!(ms);
        }
        if guard {
            projected["volume_overlap"] = json!(false);
        }
        let mut pending = vec![projected];
        if opts.lifecycle {
            for stage in ["child_started", "child_exited"] {
                pending.push(opts.stage_record(stage, ms.into(), &resources));
            }
        }
        pending
    })?;
    // The receipt was invalidated under the reservation lock. If evidence
    // changed after admission we can no longer rely on the smaller lease.
    #[cfg(unix)]
    if lease.as_ref().is_some_and(|l| !l.valid(&opts)) {
        if json {
            events.emit(
                json!({"event":"rba.guard_refused","clock":"monotonic","started":false,"exit_code":2,
            "reason":"cache_changed_before_launch","resources":resources,"trace_id":opts.trace,
            "wait_ms":waited.as_millis(),"child_ms":null,"total_ms":begin.elapsed().as_millis()}),
            );
            return Ok(2);
        }
        return Err("guard refused: cache changed before launch".into());
    }
    let mut child_start = None;
    let status = wait_for(&mut cmd, Duration::from_millis(interval), &mut |started| {
        if started {
            child_start = Some(Instant::now());
            opts.stage(&mut events, "child_started", begin, &resources);
        } else {
            sample(&mut volumes, &mut events)
        }
    });
    let ended = Instant::now();
    let status = match status {
        Ok(s) => s,
        Err(e) => {
            if opts.lifecycle {
                events.emit(json!({"event":"rba.launch_failed","clock":"monotonic","started":child_start.is_some(),
                    "exit_code":2,"trace_id":opts.trace,"resources":resources,
                    "preflight_ms":preflight,"wait_ms":waited.as_millis(),"launch_ms":ended.duration_since(admitted).as_millis(),
                    "child_ms":null,"total_ms":begin.elapsed().as_millis()}));
            }
            return Err(e);
        }
    };
    let child_start = child_start.expect("successful child has a start timestamp");
    let code = crate::exit_code(status);
    opts.stage(&mut events, "child_exited", begin, &resources);
    sample(&mut volumes, &mut events);
    let mut final_event = summary(&volumes, code, waited);
    #[cfg(unix)]
    if let Some(lease) = lease.as_mut() {
        match lease.finish(
            &opts,
            &volumes,
            code == 0 && final_event["complete"] == true,
        ) {
            Ok(overlap) => final_event["volume_overlap"] = json!(overlap),
            Err(_) => final_event["history_error"] = json!(true),
        }
    }
    if resources["cache"]["tier"] == "warm" {
        final_event["peak_bytes"] = json!(opts.warm);
    }
    if json {
        if let Some(obj) = final_event.as_object_mut() {
            obj.insert("resources".into(), resources);
            obj.insert("trace_id".into(), json!(opts.trace));
            obj.insert("clock".into(), json!("monotonic"));
            obj.insert("preflight_ms".into(), json!(preflight));
            obj.insert(
                "launch_ms".into(),
                json!(child_start.duration_since(admitted).as_millis()),
            );
            obj.insert(
                "child_ms".into(),
                json!(ended.duration_since(child_start).as_millis()),
            );
            obj.insert("teardown_ms".into(), json!(ended.elapsed().as_millis()));
            obj.insert("total_ms".into(), json!(begin.elapsed().as_millis()));
        }
        events.emit(final_event);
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
    sample: &mut impl FnMut(bool),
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
    sample(true);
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
    sample: &mut impl FnMut(bool),
    mut pause: impl FnMut(&Child, Duration) -> std::io::Result<()>,
) -> std::io::Result<ExitStatus> {
    let mut next = Instant::now() + interval;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        let delay = next.saturating_duration_since(Instant::now());
        if delay.is_zero() {
            sample(false);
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
    sample: &mut impl FnMut(bool),
) -> Result<ExitStatus> {
    let mut child = cmd.spawn()?;
    sample(true);
    Ok(wait_loop(&mut child, interval, sample, |_, delay| {
        std::thread::sleep(delay.min(Duration::from_millis(20)));
        Ok(())
    })?)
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
