# RBA · Rust Build Assistant

[![Rust checks](https://github.com/nikiz24/rba/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/nikiz24/rba/actions/workflows/ci.yml)
[简体中文](README.zh-CN.md) · [Setup](#set-up-once) · [Daily workflow](#daily-workflow) · [Disk space](#disk-space) · [Sharing demo](#sharing-demo) · [MITNC-1.0](#license)

**Give your Rust projects one cache budget and your coding agent a test plan for each edit.**

Cargo already knows what needs rebuilding. RBA manages which caches to keep across repos, so you can stop reminding your agent to clean up. It also uses your Git changes to select tests and can share compiled dependencies between trusted projects. No daemon or per-project setup.

| Problem | How RBA helps | Local example |
| --- | --- | --- |
| Running out of space | Trims incremental files first when that meets the budget | [RBA’s cache](docs/local-trial.md#16-缓存回收与复测) shrank **138.8 → 83.3 MiB** under a 96 MiB test budget. Cargo reused all 21 artifacts on an unchanged rebuild. |
| Full test runs after every edit | Selects changed packages and their dependents on request | In a [four-package workspace](#daily-workflow), a CLI edit selected **1 package** and a library edit selected **3**. |
| Compiling the same library in two repos | Shares compatible builds when you opt in | [Two apps](docs/local-trial.md#7-跨项目复用) used **87.66 MiB separately → 52.94 MiB shared**. |

You’ll see the most benefit with several repos or a multi-package workspace. For one crate with an existing `target/` and ample disk space, plain Cargo may be enough.

## Set up once

Use Rust and Cargo 1.91+ and Git with SHA-256 repository support. Tested on Linux. For **Codex**, install the CLI and user-level hooks together. For CLI only, replace the last line with `./install.sh --cli`.

```sh
git clone https://github.com/nikiz24/rba.git
cd rba
./install.sh --codex
```

Review the hooks in Codex and start a new session. Keep using `cargo check` and `cargo test`. RBA handles cache maintenance automatically and works with the standard [RTK](https://github.com/rtk-ai/rtk) hook. **Only an explicit request for affected tests changes the test scope.**

<details>
<summary>Claude Code, Gemini CLI, Copilot CLI, OpenCode, and existing installations</summary>

Once the CLI is on `PATH`, choose one command per client. Add `--dry-run` to preview an `rba init` change or `--uninstall` to undo it.

| Client | Setup | Integration |
| --- | --- | --- |
| Codex | `rba init -g --codex` | Automatic hooks, optional RTK |
| Claude Code | `rba init -g --claude` | Bash hook, client controls approval |
| Gemini CLI | `rba init -g --gemini` | Shell hook and disk alerts |
| GitHub Copilot CLI | `rba init -g --copilot` | User instructions |
| OpenCode | `rba init -g --opencode` | User-level `AGENTS.md` |
| Other agents | `rba instructions` | Prints instructions to copy |

</details>

## Daily workflow

Start with the defaults. In your Rust project, `rba doctor -- cargo check` predicts the build location. RBA manages `private` and `shared` caches. A `native` route keeps Cargo’s existing layout.

**Give your agent a task** like this in a workspace with a `codec` package and a lockfile.

> Fix the parser in `codec`. Run `rba test --affected` as you edit. Before handing back, run `cargo test --workspace --locked` and report any failures. Leave routine cache cleanup to RBA.

**From a terminal**, run these commands at the corresponding stages.

```sh
rba cargo check                     # While editing
rba test --affected                 # After a change
rba cargo test --workspace --locked # Before handoff, if required by this repo
```

**Preview the selection** with `rba plan`. For a workspace with `cli → service → codec` and one independent package, each change below is relative to `HEAD`.

| Changed file | `rba plan` previews |
| --- | --- |
| `cli/src/lib.rs` | `cargo test -p cli` |
| `codec/src/lib.rs` | `cargo test -p cli -p codec -p service` |
| `Cargo.lock` | `cargo test --workspace` |

To include committed branch changes, run `rba test --affected --base origin/main`. Selection uses default features and falls back to the workspace when scope is unclear. Keep the project’s required CI checks.

<details>
<summary>For agents and scripts</summary>

- Read `rba plan --json` for the command and reason. With `scope=workspace`, null package lists mean run all.
- Check the exit code for success. `fresh` counts reused build artifacts. Tests still run.
- Before writing a helper, run `rba reuse --find normalize --json` in the package directory. Replace `normalize` with the name you need and review the matches.

</details>

## Disk space

The default target is **20 GiB across managed builds**. Caches expire after 14 idle days. Maintenance runs after builds and protects active work. Existing native `target/` directories and Cargo downloads stay outside RBA cleanup.

| Goal | Recommended action |
| --- | --- |
| Check pressure during a session | `rba storage --json` reads free space without scanning caches. Hooks report pressure changes automatically. |
| See what takes space | `rba status` shows usage. `rba ui` opens a local dashboard in Chinese. |
| Review a cleanup | `rba gc --json` previews the plan. Get approval before manual deletion with `rba gc --apply`. |
| Try a smaller budget | `RBA_MAX_MIB=4096 rba gc --strict` previews a 4 GiB budget without saving or deleting anything. |

If that preview looks right, `rba storage --strict --max-mib 4096` saves the policy. Strict mode can evict recent caches after a build. Usage can temporarily exceed the budget. Restore defaults with `rba storage --reset`.

## Rust in a mobile or web app

**Start at the repository root**, even if Cargo lives in a subdirectory.

```sh
rba plan --apps --json                   # Decide what to verify first
rba status --apps --json                 # Measure existing local output trees
rba guard --apps --peak-mib 2048 --temp-peak-mib 256 --dry-run --json
```

If only a web source file changed, the plan puts the web checks first. A Rust core change brings all detected clients into the first round. The plan only orders checks. Keep every required CI job. Detection uses common layout markers and can miss custom integrations.

The dry run prints `can_start` and per-filesystem shortfalls without starting a process or claiming space. Here a separate temporary disk needs 256 MiB. A disk shared with the project uses the larger 2 GiB estimate. A real guard checks again before starting.

Start with the command your project already runs. Use `observe` to catch a temporary drop in free space that disappears before the build ends. Add `guard` when several agents could start large builds at once.

```sh
events=$(mktemp -d)
rba observe --events-file "$events/web.jsonl" -- pnpm run build
rba observe --json -- ./gradlew assembleDebug
rba guard --peak-mib 2048 --min-free-mib 1024 --wait-secs 60 -- xcodebuild build
rba status --json --path web/node_modules --path android/app/build
```

For automation, use `--events-file` with `observe` or `guard`. It writes one RBA JSON event per line and preserves the child's output and exit code. Each run needs a new filename in an existing directory. If the file cannot be created or a detected limit prevents writing the initial summary, the command won't start. Check for a final summary even on success. The disk can fill during a build. With `--json` alone, events share stderr with build logs.

The example guard budgets **2 GiB of new writes** and keeps **1 GiB free** on each detected filesystem. If another guard has claimed that space, it waits up to 60 seconds. Use your own estimates. Guards coordinate on Unix through the same `RBA_HOME`. Other processes can still fill the disk. Neither wrapper runs cleanup or redirects Cargo. Extra directories in `status` are read-only.

<details>
<summary>Agent workflow and output fields</summary>

- With `--apps`, `plan` lists suggested checks and existing output paths. `status` measures them on demand. `observe` and `guard` include their filesystems. Use `--path` for custom output locations. The [cross-platform example](examples/check-apps.sh) builds a Rust core for Node/WebAssembly, Apple devices and simulators, or a Linux Android NDK toolchain.
- In a dry run, read stdout even on exit 0. `can_start=false` means budget pressure. An incomplete check reports `can_start=null` and exits 2. Review `active_peak_bytes`, `shortfall_bytes` and `roles` before scheduling more work.
- In a mixed repo, try `rba doctor --json -- cargo check --manifest-path rust/Cargo.toml` from the actual build directory. The default is native. Set `RBA_MANIFEST_PRIVATE=1` for both doctor and `rba cargo` to opt into verified private layouts. Explicit overrides and existing native intermediates can keep the native route.
- Read `rba.disk_summary` for `complete` and each volume's `min_bytes` and `max_drop_bytes`. Drops include other writes. Sampling can miss short spikes. A refused guard emits `rba.guard_refused` and returns 2 before starting the command. Give nested wrappers separate files. Dry runs only use stdout.
- In a GC preview, `selected_bytes` measures logical file lengths. Use `estimated_reclaimable_bytes` for a block-based estimate that excludes retained hard links. Null means unknown. Recheck real free space after cleanup.
- Without a Git baseline, supply a complete array of workspace-relative paths to `rba plan --changes-json changes.json --json`. Include both sides of renames. This is a Rust-only preview. Keep app and CI tests. Use `rba reuse --nested --find normalize --json` to include inline modules and simple impl methods.

</details>

[Unix resource scheduling and trusted checks](docs/guard-and-pool.md) covers job and memory budgets, cold and warm disk estimates, stage timings and explicit offline check batches.

## Sharing demo

Run this [offline comparison](examples/check-sharing.sh) from the RBA checkout. It creates temporary projects, runs each app’s own test and checks Cargo’s `fresh` flag. Your settings stay unchanged.

```console
$ sh examples/check-sharing.sh
private  app_a  built common
private  app_b  built common
shared   app_a  built common
shared   app_b  reused common
```

Sharing is **off by default**. To opt in, run `rba share --root /path/to/trusted-projects` before the first build. Only group mutually trusted projects on one machine. Eligible new projects can share dependencies. Existing private or native builds keep their layout. Disable with `rba share --off`.

Chinese guides · [Setup and removal](docs/getting-started.md) · [Reference](docs/reference.zh-CN.md) · [Measurements](docs/local-trial.md) · [Compatibility](docs/github-compatibility.md)

## License

RBA is source-available under the [MIT + NO CLAUDE License (MITNC-1.0)](LICENSE). Section 2 excludes Anthropic and the other parties it defines. Independent developers may choose their own tools under the conditions in Section 2(c).
