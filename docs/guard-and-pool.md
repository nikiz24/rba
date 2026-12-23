# Scheduling guards and reusing dependencies on Unix

[简体中文](guard-and-pool.zh-CN.md)

These commands are opt-in. For a trial, choose a **new private directory on a local filesystem**, use its physical absolute path for `RBA_HOME`, and use the same binary for every participant. The directory must support advisory locks. Older clients do not enforce the new budgets. No daemon, hook or global Cargo configuration is required.

## Reserve a whole task

```sh
export RBA_HOME="$(pwd -P)/.rba-trial"
rba limits --jobs 4 --memory-mib 6144
rba guard --peak-mib 1024 --jobs 2 --memory-mib 2048 --exclusive writerA --dry-run --json
rba guard --peak-mib 1024 --jobs 2 --memory-mib 2048 --exclusive writerA \
  --wait-secs 60 --export-jobs --events-file run-1.jsonl --lifecycle --trace-id run-1 \
  -- cargo check --locked
```

- `limits` reads the current settings. Supplying values replaces the entire pair. `limits --reset` disables both. Changes require an idle state directory. An unspecified request consumes the whole configured dimension. Costs are cooperative estimates, not measurements of resident memory or CPU usage. Other programs can still consume resources.
- Choose an opaque shared key for writers to the same mutable resource. Use different keys for independent work. The preview reports requested, available and configured values, and `blocked_by`. A null limit means unconfigured. `complete=false` means the preview could not verify the state.
- The guard admits all applicable claims together. A waiting job holds no CPU, memory or disk allowance. Earlier requests for a common budget take precedence. An older request blocked on an occupied key can be bypassed by an unrelated writer. Disk-only shortages are polled. Set a finite wait to bound contention. A dead waiter's unlocked ticket is ignored and removed by a subsequent registration.
- Nested guards inherit a lease token. Declare all paths, floors and maximum costs in the outer guard. Siblings split the parent allowance, without a second global charge. A child cannot introduce another exclusive key or a cache task. The token is for coordination among cooperating processes, never a security boundary.
- `--export-jobs` requires `--jobs`. It supplies `CARGO_BUILD_JOBS` only when no explicit job argument, job count or jobserver environment is present. Match costs to the actual child settings. RBA does not rewrite the command.

## Verify cached work

```sh
rba guard --peak-mib 2048 --min-free-mib 1024 --warm-peak-mib 256 \
  --task local-check --cache-marker .ready --fingerprint inputs-v1-toolchain-v1 \
  --margin-mib 64 --dry-run --json
```

Replace the preview flags with `-- COMMAND ...` to run. The caller owns the marker. Publish or update it only after the corresponding cache is ready. Supply a new opaque fingerprint whenever inputs, toolchain, configuration or cache meaning changes. RBA does not infer those changes. Use nonsecret ASCII identifiers of 1–128 characters containing letters, digits, `.`, `_` or `-`.

A previous complete successful run must match the regular, single-link marker, its path, parent identity, metadata, fingerprint and volume set. Evidence is rechecked while waiting. A late change after admission refuses launch. A failed or incompletely sampled run leaves no usable receipt. The hard floor, separate temporary-volume estimate and storage policy still apply. Keep the marker and data stable during the operation. No filesystem check prevents concurrent modification by a nonparticipant.

`resources.cache` gives the tier, reason and per-volume histories in the same order as `volumes`. For each tier the last 16 complete, nonoverlapping samples give a range and, after two samples, a suggested peak equal to the maximum plus the requested margin. This is advisory only. `drop_minus_peak_bytes` compares observed free-space loss with the reserved peak. `volume_overlap` detects other participating guards, while unrelated writes and unsampled spikes remain possible. No automatic resizing or cleanup occurs in `guard`.

Task records live in `reservations/history/`, separate from active reservations and queue tickets. Previews read either layout without changing it. With no active guard, a registration can move up to 64 recognized legacy records. A task with conflicting records in both locations is refused. Keep all participants on the same version and reuse a stable task name across builds. Put changing inputs in `--fingerprint`.

## Read timings

Use a fresh events filename per run. `--lifecycle` adds `received`, `admitted`, `child_started` and `child_exited` events with the `rba.` prefix. The final `rba.disk_summary` separates preflight, wait, launch, child, teardown and total monotonic milliseconds. Rounding each component can lose a few milliseconds. Refusal or launch failure leaves `child_ms` null. Check for a terminal record. A write failure does not rerun the child.

Trace IDs stay in the event stream. Lifecycle records suppress paths, commands and environment values. Existing plain JSON reports and dry runs may contain paths. A resource reservation is independent of the dedicated events file.

## Check trusted workspaces

```sh
rba pool trust /physical/workspace-a /physical/workspace-b /physical/helper
rba pool check --manifest-path /physical/workspace-a/Cargo.toml --target-dir /physical/output-a
rba pool check --manifest-path /physical/workspace-a/Cargo.toml \
  --manifest-path /physical/workspace-b/Cargo.toml \
  --manifest-path /physical/workspace-a/Cargo.toml --diagnose --group-independent
rba pool trust --off
```

`trust` replaces the entire list. Include each workspace root and each external path package root. Trust only code and toolchains you are willing to run. Build scripts and procedural macros may execute. This is not a sandbox. Disabling trust leaves managed intermediates subject to normal storage policy. Do not edit trust while a batch runs.

- The route runs `cargo check --offline --locked --workspace --lib` on Cargo 1.91+ with incremental units disabled by default. Supply `--features LIST`, `--all-features`, `--no-default-features` or `--target TRIPLE` as needed. It requires a lockfile and locally available dependencies. Cargo reads configuration relative to the invocation directory. Nonempty configuration beyond comments, custom compilers or wrappers, layout overrides, unverifiable sources and identity changes are refused. JSON reports a reason code and exits 2. `--private` uses the same validation and a separate build directory.
- Workspace and member manifests are accepted. The output directory stays per workspace. A single request can specify `--target-dir`. Shared intermediates use a locked managed slot. Local workspace units have distinct compiler wrapper paths. External local packages bind by name to one verified path and directory identity. Cargo decides which artifacts are compatible. Delivery builds and the normal proxy are unchanged.
- One JSON row per attempted check reports original index, route, status, fresh and rebuilt artifact counts, local fresh count, metadata time, writer lock wait and elapsed milliseconds. The writer lock time excludes Cargo's internal waits. The first failure ends the batch. A compiler failure preserves Cargo's exit code. For full diagnostics run the corresponding Cargo command privately.
- `--diagnose` opts into Cargo trace counters for compiler info cache hits and misses. Unavailable counters are null. Compilation log text is discarded. After repeated all-fresh checks with probe misses, a batch suggests comparing private and grouped runs. Nothing edits Cargo's internal probe data.
- Up to 64 requests execute in input order. Only use `--group-independent` for work without ordering or priority constraints. It coalesces identical manifest paths in first-seen order, retaining original indices. Grouping can reduce probe misses when changing wrappers. It can still cost more than separate warm directories. Keep dependent steps in separate ordered calls.
- For global admission, wrap the pool command in `guard`. Give all writers to the same pool the same `--exclusive` key to avoid holding job credits during writer contention.

## Adaptive private snapshots

`pool check --adaptive` starts in the shared pool. On macOS a successful cold check can seed that same workspace's private directory with an atomic copy-on-write clone under both writer locks. The workspace wrapper and output identity stay fixed. No hard links, byte-copy fallback or edits to compiler metadata are used. `snapshot=unavailable` means subsequent checks will continue to use the shared pool. The ordinary shared and forced-private routes are unchanged.

A published snapshot uses the private writer. With `--adaptive --partition-toolchain`, a shared check can also reuse verified metadata on Linux and other systems without snapshots. Look for `decision=shared_route_cached` and `metadata_cached=true`. Cargo still runs every time. Check its exit code and the `fresh` and `rebuilt` counts to see what actually compiled.

Only static, default-feature workspace roots qualify. RBA verifies the trust group, toolchain partition, package identities, manifests, lockfile, environment and target path. A parent `Cargo.toml`, writer contention, ambiguous inputs or external workspace inheritance trigger fresh Cargo metadata. If a package has joined an untrusted workspace, the check stops before building its siblings.

Forced private checks use separate slots from adaptive snapshots. After upgrading, older ambiguous partition directories are left to normal GC. The first check may rebuild some units. Summed file sizes can count cloned blocks more than once.

Use `--cargo-json` for Cargo's native message stream or `--human` for ordinary compiler output. Both send routing information to stderr. They are mutually exclusive with probe diagnostics. Omit both to collect redacted JSON metrics.

## Toolchain partitions

```sh
rba pool check --manifest-path Cargo.toml --adaptive --partition-toolchain
rba pool check --manifest-path Cargo.toml --adaptive --partition-toolchain --incremental
rba status --json
```

`--partition-toolchain` partitions shared builds, private snapshots, routing records and outputs by canonical Cargo and rustc paths, executable identities, verbose versions, target and incremental mode. Versions are probed on first use and when executable identities change. Rustup proxies are resolved in the current directory every time. A matching standard pair runs directly from the selected toolchain directory. Unknown shell dispatchers trigger fresh probes and disable graph reuse. Use a trusted PATH and trusted tools. Cargo runs on every check and determines freshness.

`--toolchain-key LABEL` enables partitioning and adds a label of up to 64 ASCII letters, digits, dots, underscores or hyphens without a leading hyphen. Detection and trust checks remain mandatory. Use `--incremental` with adaptive partitions to enable rustc incremental units. Conflicting environment settings are refused. Existing unpartitioned caches remain subject to the original policy.

JSON includes `partition`, `compiler_route`, `decision`, `toolchain_cached`, `toolchain_us` and `incremental`. Metadata time includes toolchain detection. Use `status --json` for per-slot partition, byte counts and last use. Set `RBA_MAX_MIB` for the total budget and preview eviction with `gc --strict --json`. Busy slots are skipped. Cloned blocks can be counted more than once. Small version and routing records live outside build directories.
