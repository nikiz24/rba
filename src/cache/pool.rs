//! Explicit, fail-closed check-only route. Unlike the transparent proxy it
//! never guesses trust from a common parent, or shares delivery artifacts.
pub(super) mod toolchain;
use super::*;
use crate::metadata;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufRead, Write},
    os::unix::fs::OpenOptionsExt,
    time::Instant,
};

const HELP: &str = "rba pool trust DIR [DIR ...] | --off
rba pool check --manifest-path FILE [--target-dir DIR] [--private | --adaptive] [--diagnose | --cargo-json | --human]
    [--features LIST | --all-features] [--no-default-features] [--target TRIPLE]
    [--partition-toolchain] [--toolchain-key LABEL] [--incremental]
    [--manifest-path FILE ...] [--group-independent]
Runs cargo check --offline --locked --workspace --lib. JSON metrics on stdout.
Repeat manifests for a bounded batch. Reordering requires independent requests.";
type Trust = BTreeMap<PathBuf, String>;
const MAX_ROUTE_BYTES: u64 = 64 * 1024;

fn plain(path: &Path) -> bool {
    path.is_absolute() && path.canonicalize().is_ok_and(|p| p == path)
}

fn approved(dir: &Path) -> Result<String> {
    if !plain(dir)
        || dir.parent().is_none()
        || !dir
            .join("Cargo.toml")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
    {
        return Err("unverified_directory".into());
    }
    Ok(layout::instance(dir)?)
}

fn checked_lock(p: &Path) -> Result<File> {
    let f = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(p)?;
    if !f.metadata()?.is_file() {
        return Err("unsafe_lock".into());
    }
    Ok(f)
}

fn load(base: &Path) -> Result<Trust> {
    let file = base.join("trusted-checks.json");
    if !file
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= 65536)
    {
        return Err("trust_not_configured".into());
    }
    let roots: Trust = serde_json::from_slice(&fs::read(&file)?)?;
    if roots.is_empty() {
        return Err("trust_not_configured".into());
    }
    for (root, id) in &roots {
        if approved(root).as_ref().ok() != Some(id) {
            return Err("directory_changed".into());
        }
    }
    Ok(roots)
}

fn configure(base: &Path, args: &[&str]) -> Result<()> {
    if args.is_empty() || args.len() > 64 {
        return Err(HELP.into());
    }
    let mut roots = Trust::new();
    if args != ["--off"] {
        for name in args {
            let path = env::current_dir()?.join(name);
            let id = approved(&path)?;
            roots.insert(path, id);
        }
    }
    fs::create_dir_all(base)?;
    if !real_dir(base) || !plain(base) {
        return Err("invalid_cache".into());
    }
    let gate = checked_lock(&base.join("trust.lock"))?;
    gate.try_lock().map_err(|_| "active_checks")?;
    let data = serde_json::to_vec(&roots)?;
    if data.len() > 65536 {
        return Err("trust_list_too_large".into());
    }
    let tmp = base.join(format!(".trust-{}", std::process::id()));
    let mut f = File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(&data)?;
    fs::rename(tmp, base.join("trusted-checks.json"))?;
    println!("{}", json!({"trusted_directories":roots.len()}));
    Ok(())
}

// Never parse a subset of TOML as a complete Cargo configuration. Even a
// target-specific or inherited config could redirect the build or a wrapper.
fn environment(opts: &Options) -> Result<()> {
    if explicit_location() {
        return Err("explicit_output".into());
    }
    if [
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "CARGO_BUILD_RUSTC_WRAPPER",
        "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
        "CARGO_BUILD_RUSTC",
        "RUSTC",
        "CARGO_BUILD_INCREMENTAL",
        "CARGO_BUILD_TARGET",
        "RUSTC_BOOTSTRAP",
    ]
    .iter()
    .any(|k| env::var_os(k).is_some())
        || env::var_os("CARGO_INCREMENTAL")
            .is_some_and(|v| v != if opts.incremental { "1" } else { "0" })
        || (opts.diagnose && env::var_os("CARGO_LOG").is_some())
    {
        return Err("conflicting_environment".into());
    }
    let cwd = env::current_dir()?;
    let home = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".cargo")));
    for dir in cwd.ancestors().map(|d| d.join(".cargo")).chain(home) {
        for name in ["config", "config.toml"] {
            let file = dir.join(name);
            match file.symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Ok(m)
                    if m.is_file()
                        && m.len() <= 65536
                        && plain(&file)
                        && fs::read_to_string(file)?
                            .lines()
                            .all(|s| s.trim().is_empty() || s.trim_start().starts_with('#')) => {}
                _ => return Err("unverified_config".into()),
            }
        }
    }
    Ok(())
}

#[derive(Default)]
struct Options<'a> {
    manifests: Vec<PathBuf>,
    target_dir: Option<PathBuf>,
    target: Option<&'a str>,
    features: Vec<&'a str>,
    private: bool,
    adaptive: bool,
    partition: bool,
    label: Option<&'a str>,
    incremental: bool,
    cargo_json: bool,
    human: bool,
    diagnose: bool,
    group: bool,
}

impl<'a> Options<'a> {
    fn parse(args: &[&'a str]) -> Result<Self> {
        let mut opts = Self::default();
        let cwd = env::current_dir()?;
        let mut args = args.iter().copied();
        while let Some(arg) = args.next() {
            let mut next = || {
                args.next()
                    .filter(|s| !s.is_empty() && !s.starts_with('-'))
                    .ok_or(HELP)
            };
            match arg {
                "--manifest-path" => opts.manifests.push(cwd.join(next()?)),
                "--target-dir" if opts.target_dir.is_none() => {
                    opts.target_dir = Some(cwd.join(next()?))
                }
                "--private" => opts.private = true,
                "--adaptive" => opts.adaptive = true,
                "--partition-toolchain" => opts.partition = true,
                "--incremental" => opts.incremental = true,
                "--toolchain-key" if opts.label.is_none() => {
                    let value = next()?;
                    if value.len() > 64
                        || !value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                    {
                        return Err("invalid_toolchain_key".into());
                    }
                    opts.partition = true;
                    opts.label = Some(value);
                }
                "--cargo-json" => opts.cargo_json = true,
                "--human" => opts.human = true,
                "--diagnose" => opts.diagnose = true,
                "--group-independent" => opts.group = true,
                "--features" => opts.features.extend([arg, next()?]),
                "--no-default-features" | "--all-features" => opts.features.push(arg),
                "--target" if opts.target.is_none() => opts.target = Some(next()?),
                _ => return Err(HELP.into()),
            }
        }
        if !(1..=64).contains(&opts.manifests.len())
            || opts.manifests.len() > 1 && opts.target_dir.is_some()
            || opts.private && opts.adaptive
            || opts.incremental && (!opts.partition || !opts.adaptive)
            || (opts.cargo_json as u8 + opts.human as u8 + opts.diagnose as u8 > 1)
        {
            return Err(HELP.into());
        }
        Ok(opts)
    }
}

#[derive(PartialEq)]
struct Graph {
    local: BTreeSet<PathBuf>,
    root: PathBuf,
    owner: String,
    bindings: BTreeMap<String, PathBuf>,
}

fn resolve(manifest: &Path, trust: &Trust, opts: &Options) -> Result<Graph> {
    if !plain(manifest)
        || manifest.file_name().is_none_or(|n| n != "Cargo.toml")
        || !trust.keys().any(|dir| manifest.starts_with(dir))
    {
        return Err("untrusted_manifest".into());
    }
    let data = metadata::locked_graph(manifest, &opts.features, opts.target_dir.as_deref())
        .map_err(|_| "offline_metadata")?;
    let root = PathBuf::from(data["workspace_root"].as_str().ok_or("unknown_workspace")?);
    if !trust.contains_key(&root) {
        return Err("untrusted_workspace".into());
    }
    let target = opts
        .target_dir
        .clone()
        .unwrap_or_else(|| root.join("target"));
    if data["build_directory"] != data["target_directory"]
        || data["target_directory"].as_str().map(Path::new) != Some(&target)
    {
        return Err("custom_layout".into());
    }
    let members = data["workspace_members"]
        .as_array()
        .ok_or("missing_members")?;
    let mut local = BTreeSet::new();
    let mut bindings = BTreeMap::new();
    let mut matched = manifest == root.join("Cargo.toml");
    for pkg in data["packages"].as_array().ok_or("missing_packages")? {
        if let Some(src) = pkg["source"].as_str() {
            if !src.starts_with("registry+") && !src.starts_with("sparse+") {
                return Err("unsupported_source".into());
            }
            continue;
        }
        let file = Path::new(pkg["manifest_path"].as_str().ok_or("missing_manifest")?);
        let dir = file.parent().ok_or("missing_package")?;
        let member = members.contains(&pkg["id"]);
        if !plain(file) || !(member && dir.starts_with(&root) || trust.contains_key(dir)) {
            return Err("untrusted_path_dependency".into());
        }
        matched |= member && file == manifest;
        local.insert(dir.to_path_buf());
        if !member {
            let name = pkg["name"].as_str().ok_or("missing_package_name")?;
            if bindings.insert(name.to_owned(), dir.to_owned()).is_some() {
                return Err("ambiguous_local_package".into());
            }
        }
    }
    if !matched {
        return Err("unverified_member".into());
    }
    Ok(Graph {
        owner: layout::private_owner(&root, &local)?,
        local,
        root,
        bindings,
    })
}

// A route can describe a snapshot or a toolchain-partitioned shared check.
// It never stands in for running Cargo, even when every input matches.
fn proof(manifest: &Path, graph: &Graph, group: &str, opts: &Options) -> Option<String> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    use std::os::unix::fs::MetadataExt;
    if !opts.adaptive
        || opts.target.is_some()
        || !opts.features.is_empty()
        || manifest != graph.root.join("Cargo.toml")
        || !plain(manifest)
    {
        return None;
    }
    // A standalone package can become a member without its own manifest
    // or lockfile changing. Let Cargo resolve any possible parent workspace.
    for ancestor in graph.root.ancestors().skip(1) {
        match ancestor.join("Cargo.toml").symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            _ => return None,
        }
    }
    let mut hash = DefaultHasher::new();
    "route-v2".hash(&mut hash);
    group.hash(&mut hash);
    graph.owner.hash(&mut hash);
    graph.bindings.hash(&mut hash);
    env::current_dir().ok()?.hash(&mut hash);
    opts.target_dir.hash(&mut hash);
    for key in [
        "RUSTUP_TOOLCHAIN",
        "RUSTUP_HOME",
        "PATH",
        "CARGO_HOME",
        "HOME",
    ] {
        if !opts.partition || matches!(key, "HOME" | "CARGO_HOME") {
            env::var_os(key).hash(&mut hash);
        }
    }
    let external = graph
        .bindings
        .values()
        .map(PathBuf::as_path)
        .collect::<BTreeSet<_>>();
    let mut files = graph
        .local
        .iter()
        .map(|dir| dir.join("Cargo.toml"))
        .collect::<BTreeSet<_>>();
    files.insert(manifest.to_owned());
    files.insert(graph.root.join("Cargo.lock"));
    for file in files {
        if !plain(&file) {
            return None;
        }
        let m = file.symlink_metadata().ok()?;
        if !m.is_file() || m.len() > 4 * 1024 * 1024 {
            return None;
        }
        let bytes = fs::read(&file).ok()?;
        if file.ends_with("Cargo.toml") && bytes.iter().any(|b| b"*?\\".contains(b)) {
            return None;
        }
        // A non-member can inherit a path dependency from a different
        // workspace root that is absent from metadata.packages. Never
        // reuse this route when inheritance is possible. Escaped TOML
        // keys already fail the backslash check above.
        if file.ends_with("Cargo.toml")
            && external.contains(file.parent()?)
            && bytes.windows(b"workspace".len()).any(|w| w == b"workspace")
        {
            return None;
        }
        file.hash(&mut hash);
        (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()).hash(&mut hash);
        bytes.hash(&mut hash);
    }
    Some(format!("{:016x}", hash.finish()))
}
fn private_key(graph: &Graph, group: &str, opts: &Options) -> String {
    // A forced private build creates its directory before Cargo succeeds.
    // Never adopt ambiguous old partition directories as published snapshots.
    let namespace = if opts.partition && opts.private {
        format!("partition-private-v2:{group}")
    } else if opts.partition {
        format!("partition-check-v2:{group}")
    } else if opts.adaptive {
        format!("adaptive:{group}")
    } else {
        "check".to_owned()
    };
    format!(
        "private:{}:{}",
        key(&format!("{namespace}:{}", graph.owner)),
        graph.root.display()
    )
}
fn cached_graph(
    base: &Path,
    path: &Path,
    manifest: &Path,
    trust: &Trust,
    group: &str,
    opts: &Options,
) -> Option<(Graph, String)> {
    let root = manifest.parent()?.to_owned();
    if !opts.adaptive || !trust.contains_key(&root) {
        return None;
    }
    let m = path.symlink_metadata().ok()?;
    if !m.is_file() || m.len() > MAX_ROUTE_BYTES {
        return None;
    }
    let (local, bindings, sig): (BTreeSet<PathBuf>, BTreeMap<String, PathBuf>, String) =
        serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    if !local
        .iter()
        .all(|p| p.starts_with(&root) || trust.contains_key(p))
        || !bindings
            .values()
            .all(|p| trust.contains_key(p) && local.contains(p))
    {
        return None;
    }
    let graph = Graph {
        owner: layout::private_owner(&root, &local).ok()?,
        local,
        root,
        bindings,
    };
    if proof(manifest, &graph, group, opts)? != sig {
        return None;
    }
    // Without a toolchain partition only reuse a private snapshot route.
    if !opts.partition {
        let slot = base.join(key(&private_key(&graph, group, opts)));
        if !real_dir(&slot) || !real_dir(&slot.join("build")) {
            return None;
        }
    }
    Some((graph, sig))
}
fn remember(path: &Path, graph: &Graph, sig: &str) -> io::Result<()> {
    let bytes = serde_json::to_vec(&(&graph.local, &graph.bindings, sig))?;
    if bytes.len() as u64 > MAX_ROUTE_BYTES {
        return Ok(());
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let mut f = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = f.write_all(&bytes).and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn wrapper(dir: &Path) -> Result<PathBuf> {
    let path = dir.join("env");
    let binary = Path::new("/usr/bin/env");
    match std::os::unix::fs::symlink(binary, &path) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
        _ => (),
    }
    if fs::read_link(&path)? != binary || !binary.is_file() {
        return Err("unsafe_wrapper".into());
    }
    Ok(path)
}

fn counters(cmd: &mut Command, diagnose: bool) -> Result<(i32, Value)> {
    if diagnose {
        cmd.env("CARGO_LOG", "cargo::util::rustc=trace");
    }
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let err = child.stderr.take().unwrap();
    // Consume in parallel so a verbose Cargo cannot fill its stderr pipe.
    // Never retain or echo compiler invocations, environment or source paths.
    let reader = std::thread::spawn(move || -> io::Result<_> {
        let (mut hit, mut miss) = (0u64, 0u64);
        for line in io::BufReader::new(err).lines() {
            let line = line?;
            if line.ends_with("rustc info cache hit") {
                hit += 1;
            }
            if line.ends_with("rustc info cache miss") {
                miss += 1;
            }
        }
        Ok((hit, miss))
    });
    let mut fresh = 0usize;
    let mut built = 0usize;
    let mut local = 0usize;
    let mut finished = false;
    let out = child.stdout.take().unwrap();
    let result = io::BufReader::new(out)
        .split(b'\n')
        .try_for_each(|line| -> io::Result<()> {
            let Ok(v) = serde_json::from_slice::<Value>(&line?) else {
                return Ok(());
            };
            match v["reason"].as_str() {
                Some("build-finished") => finished = v["success"] == true,
                Some("compiler-artifact") if v["fresh"] == true => {
                    fresh += 1;
                    if v["package_id"]
                        .as_str()
                        .is_some_and(|p| p.starts_with("path+"))
                    {
                        local += 1;
                    }
                }
                Some("compiler-artifact") => built += 1,
                _ => (),
            }
            Ok(())
        });
    let code = crate::exit_code(child.wait()?);
    result?;
    let (hit, miss) = reader.join().map_err(|_| "diagnostics_failed")??;
    if code == 0 && !finished {
        return Err("incomplete_cargo_stream".into());
    }
    let probes = (diagnose && hit + miss > 0).then(|| json!({"hits":hit,"misses":miss}));
    Ok((
        code,
        json!({"fresh":fresh,"rebuilt":built,"local_fresh":local,"probes":probes}),
    ))
}

fn verify_target(base: &Path, target: &Path) -> Result<()> {
    if target.starts_with(base)
        || target
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        || target.ancestors().any(|p| match p.symlink_metadata() {
            Err(e) => e.kind() != io::ErrorKind::NotFound,
            Ok(m) => !m.is_dir(),
        })
    {
        return Err("unsafe_target".into());
    }
    Ok(())
}

// Clone only the successful build of this exact workspace while holding
// both writer locks. No hard links, byte-copy fallback, or probe-file edits.
// The same workspace wrapper is used on both sides of the handoff.
#[cfg(target_os = "macos")]
fn snapshot(src: &Path, dest: &Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let from = CString::new(src.as_os_str().as_bytes())?;
    let stage = dest.with_file_name(format!(".snapshot-{}", std::process::id()));
    let to = CString::new(stage.as_os_str().as_bytes())?;
    // SAFETY: both paths are NUL-terminated and live across clonefile.
    // CLONE_NOFOLLOW prevents following the source root if it changes.
    if unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), 1) } != 0 {
        return Err(io::Error::last_os_error());
    }
    fs::rename(stage, dest)
}

#[cfg(not(target_os = "macos"))]
fn snapshot(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

fn writer(dir: &Path) -> Result<(File, bool)> {
    let lock = checked_lock(&dir.join("check.lock"))?;
    let waited = match lock.try_lock() {
        Ok(()) => false,
        Err(fs::TryLockError::WouldBlock) => {
            lock.lock()?;
            true
        }
        Err(fs::TryLockError::Error(e)) => return Err(e.into()),
    };
    Ok((lock, waited))
}

fn check(base: &Path, trust: &Trust, opts: &Options, index: usize) -> Result<(i32, Value)> {
    let start = Instant::now();
    let manifest = &opts.manifests[index];
    environment(opts)?;
    if let Some(p) = &opts.target_dir {
        verify_target(base, p)?;
    }
    if opts.target.is_some_and(|s| {
        !s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
            || s.ends_with(".json")
    }) {
        return Err("unsupported_target".into());
    }
    if !plain(manifest)
        || manifest.file_name().is_none_or(|n| n != "Cargo.toml")
        || !trust.keys().any(|dir| manifest.starts_with(dir))
    {
        return Err("untrusted_manifest".into());
    }
    let partition = opts
        .partition
        .then(|| toolchain::Partition::detect(base, opts))
        .transpose()?;
    let mut group = key(&serde_json::to_string(trust)?);
    if let Some(p) = &partition {
        group = key(&format!("check:{group}:{}", p.id));
    }
    let graph_id = key(manifest.to_str().ok_or("invalid_manifest")?);
    let path = base.join(format!(
        "check-graph-{}",
        if opts.partition {
            key(&format!("{graph_id}:{group}"))
        } else {
            graph_id
        }
    ));
    let may_cache = partition.as_ref().is_none_or(|p| !p.opaque);
    let previous = may_cache
        .then(|| cached_graph(base, &path, manifest, trust, &group, opts))
        .flatten();
    let mut cached = previous.is_some();
    let (graph, sig) = match previous {
        Some((g, sig)) => (g, Some(sig)),
        None => {
            let g = resolve(manifest, trust, opts)?;
            let sig = if may_cache {
                proof(manifest, &g, &group, opts)
            } else {
                None
            };
            (g, sig)
        }
    };
    let metadata_time = start.elapsed();
    let private_owner = private_key(&graph, &group, opts);
    let (private, pin) = slot(base, &private_owner)?;
    let since = Instant::now();
    // Wait for the project first. Only private builds skip the shared writer.
    let mut locks = Vec::new();
    let mut waited = false;
    if opts.adaptive || opts.private {
        let (lock, busy) = writer(&private)?;
        locks.push(lock);
        waited = busy;
    }
    let destination = private.join("build");
    let isolated = opts.private || (opts.adaptive && real_dir(&destination));
    let owner = if isolated {
        private_owner
    } else {
        format!("shared:{}/check-{group}", base.display())
    };
    let (dir, lease) = slot(base, &owner)?;
    if !isolated {
        let (lock, busy) = writer(&dir)?;
        locks.push(lock);
        waited |= busy;
    }
    let lock_ms = since.elapsed().as_millis();
    let recheck = Instant::now();
    environment(opts)?;
    if load(base)? != *trust || !plain(manifest) {
        return Err("identity_changed".into());
    }
    // Recheck after taking both locks. Contention always forces resolution,
    // even if the inputs now appear unchanged.
    if waited
        || (cached && !opts.partition && !isolated)
        || (sig.is_some() && proof(manifest, &graph, &group, opts) != sig)
    {
        if resolve(manifest, trust, opts)? != graph {
            return Err("identity_changed".into());
        }
        cached = false;
    }
    if let Some(p) = &partition {
        if waited || !p.cached {
            p.revalidate()?;
        }
        p.mark(&dir)?;
        if opts.adaptive && !isolated {
            p.mark(&private)?;
        }
    }
    let metadata_ms = (metadata_time + recheck.elapsed()).as_millis();
    let wrapper = wrapper(&private)?;
    let shared = share::Shared::explicit(owner, wrapper, graph.bindings.clone());
    shared
        .bind(&dir, true)
        .map_err(|_| "conflicting_local_binding")?;
    if opts.adaptive && !isolated {
        shared
            .bind(&private, true)
            .map_err(|_| "conflicting_private_binding")?;
        if destination.symlink_metadata().is_ok() {
            return Err("unsafe_private_build".into());
        }
    }
    let build = dir.join("build");
    fs::create_dir_all(&build)?;
    if !real_dir(&build) {
        return Err("unsafe_pool".into());
    }
    let target = opts
        .target_dir
        .clone()
        .unwrap_or_else(|| graph.root.join("target"));
    // Keep final output locks separate too. Cargo owns its probe files.
    let target = if let Some(p) = &partition {
        target.join(".rba-check").join(&p.id)
    } else {
        target
    };
    verify_target(base, &target)?;
    let mut cmd = partition
        .as_ref()
        .map_or_else(|| Command::new("cargo"), toolchain::Partition::cargo);
    cmd.args([
        "check",
        "--locked",
        "--offline",
        "--workspace",
        "--lib",
        "--manifest-path",
    ])
    .arg(manifest)
    .arg("--target-dir")
    .arg(target)
    .arg("--config")
    .arg(cargo_config("build-dir", &build)?)
    .arg("--config")
    .arg(cargo_config("rustc-workspace-wrapper", &shared.wrapper)?)
    .args(&opts.features)
    .env(
        "CARGO_INCREMENTAL",
        if opts.incremental { "1" } else { "0" },
    );
    if let Some(target) = opts.target {
        cmd.arg("--target").arg(target);
    }
    limit_parallelism(&mut cmd, &[]);
    gc::invalidate(&dir)?;
    lease.set_modified(SystemTime::now())?;
    if !opts.human {
        cmd.arg("--message-format=json");
    }
    let (code, mut row) = if opts.human || opts.cargo_json {
        (crate::exit_code(cmd.status()?), json!({}))
    } else {
        counters(&mut cmd, opts.diagnose)?
    };
    if code == 0 && opts.adaptive && !isolated {
        let started = Instant::now();
        if cfg!(target_os = "macos") {
            gc::invalidate(&private)?;
            pin.set_modified(SystemTime::now())?;
        }
        row["snapshot"] = json!(match snapshot(&build, &destination) {
            Ok(()) => "ready",
            Err(_) => "unavailable",
        });
        row["snapshot_ms"] = json!(started.elapsed().as_millis());
    }
    if code == 0
        && !cached
        && (opts.partition || isolated || row["snapshot"] == "ready")
        && let Some(sig) = sig
        && proof(manifest, &graph, &group, opts).as_ref() == Some(&sig)
    {
        let _ = remember(&path, &graph, &sig);
    }
    if let Some(p) = partition {
        row["partition"] = json!(p.id);
        row["toolchain_cached"] = json!(p.cached);
        row["toolchain_us"] = json!(p.micros);
        row["compiler_route"] = json!(if p.opaque {
            "dispatcher"
        } else if p.proxy {
            "rustup"
        } else {
            "direct"
        });
        row["incremental"] = json!(opts.incremental);
        row["decision"] = json!(match (opts.adaptive, isolated) {
            (true, true) => "private_snapshot",
            (true, false) if cached => "shared_route_cached",
            (true, false) => "cold_partition",
            (false, true) => "forced_private",
            (false, false) => "forced_shared",
        });
    }
    row["metadata_cached"] = json!(cached);
    row["metadata_ms"] = json!(metadata_ms);
    if code != 0 {
        row["reason_code"] = json!("cargo_failed");
    }
    if opts.diagnose && row["probes"].is_null() {
        row["probe_status"] = json!("unknown");
    }
    row["index"] = json!(index);
    row["status"] = json!(code);
    row["route"] = json!(if isolated { "private" } else { "shared" });
    row["lock_ms"] = json!(lock_ms);
    row["elapsed_ms"] = json!(start.elapsed().as_millis());
    Ok((code, row))
}

fn execute(args: &[&str]) -> Result<i32> {
    let base = root()?;
    match args {
        ["trust", dirs @ ..] => {
            configure(&base, dirs)?;
            Ok(0)
        }
        ["check", flags @ ..] => {
            let opts = Options::parse(flags)?;
            if !real_dir(&base) || !plain(&base) {
                return Err("trust_not_configured".into());
            }
            let gate = checked_lock(&base.join("trust.lock"))?;
            gate.lock_shared()?;
            let trust = load(&base)?;
            let policy = Policy::load(&base)?;
            let mut order = (0..opts.manifests.len()).collect::<Vec<_>>();
            if opts.group {
                // Stable within each explicit independent group.
                order.sort_by_key(|&i| opts.manifests.iter().position(|p| p == &opts.manifests[i]));
            }
            let mut hot_misses = 0;
            for index in order {
                policy.check(&base)?;
                let (code, mut row) = match check(&base, &trust, &opts, index) {
                    Ok(pair) => pair,
                    Err(e) => {
                        return Ok(refuse(
                            e.to_string(),
                            Some(index),
                            opts.cargo_json || opts.human,
                        ));
                    }
                };
                // check() has released its writer and both owner leases.
                if auto_enabled() {
                    if policy.strict {
                        if gc::enforce(&base, policy).is_err() {
                            row["storage_status"] = json!("incomplete");
                        }
                    } else {
                        let _ = schedule(&base);
                    }
                }
                if code == 0
                    && row["rebuilt"] == 0
                    && row["fresh"] != 0
                    && row["probes"]["misses"].as_u64().is_some_and(|n| n > 0)
                {
                    hot_misses += 1;
                    if hot_misses >= 2 && !opts.private {
                        row["recommendation"] = json!("compare_private_or_group_independent");
                    }
                }
                if opts.human || opts.cargo_json {
                    eprintln!("[rba] route={} snapshot={}", row["route"], row["snapshot"]);
                } else {
                    println!("{row}");
                }
                if code != 0 {
                    return Ok(code);
                }
            }
            Ok(0)
        }
        _ => Err(HELP.into()),
    }
}

pub(crate) fn run(args: &[&str]) -> Result<i32> {
    if matches!(args, ["--help"] | ["-h"]) {
        println!("{HELP}");
        return Ok(0);
    }
    match execute(args) {
        Ok(code) => Ok(code),
        Err(error) => Ok(refuse(
            error.to_string(),
            None,
            args.contains(&"--cargo-json") || args.contains(&"--human"),
        )),
    }
}

fn refuse(reason: String, index: Option<usize>, native: bool) -> i32 {
    let code = if !reason.is_empty() && reason.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
    {
        reason.as_str()
    } else {
        "pool_unavailable"
    };
    let row = json!({"index":index,"status":2,"route":"refused","reason_code":code});
    if native {
        eprintln!("[rba] {row}");
    } else {
        println!("{row}");
    }
    2
}
