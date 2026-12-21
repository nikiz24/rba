# RBA · Rust Build Assistant

[![Rust checks](https://github.com/nikiz24/rba/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/nikiz24/rba/actions/workflows/ci.yml)
[简体中文](README.zh-CN.md) · [Quick start](#quick-start) · [Agent setup](#agent-setup) · [For coding agents](#for-coding-agents) · [MITNC-1.0](#license)

**RBA uses your Git changes to select Rust packages to test and automatically reclaims space from idle builds.** You and your coding agent can reuse build artifacts across sessions without a daemon or per-project setup.

Edit `codec` in a workspace where `cli` depends on `service` and `service` depends on `codec`. RBA selects all three and skips the unrelated fourth crate.

```console
$ rba plan
rba: vs HEAD, changed codec + transitive consumers (default features)
cargo test -p cli -p codec -p service
```

`rba plan` compares the working tree with `HEAD` and previews the test command. **`rba test --affected` runs it.** If RBA cannot determine the impact, it selects the whole workspace. An explicit `cargo test --workspace` always keeps its scope.

## Quick start

Tested on Linux with Rust and Cargo 1.91+. Use Git with SHA-256 repository support to clone the source.

```sh
git clone https://github.com/nikiz24/rba.git
cd rba
./install.sh --cli
rba --version
```

Keep Cargo’s bin directory on your `PATH`. The `--cli` flag leaves agent settings unchanged. For a one-step Codex setup, use `./install.sh --codex` instead.

Run [the demo](examples/check-sharing.sh) from this checkout to verify that a second project reuses a dependency. It uses temporary projects and leaves your sharing settings untouched.

```console
$ sh examples/check-sharing.sh
...
PASS  app_b reused common
```

In your own Rust project, try `rba doctor -- cargo check` to see where artifacts would go, then `rba cargo check` to build. Use `rba bypass cargo check` to compare with Cargo directly.

## Agent setup

Choose one command per client. For `rba init`, add `--dry-run` to preview the user-level change or `--uninstall` to undo it.

| Client | Setup | What happens |
| --- | --- | --- |
| Codex | `rba init -g --codex` | Wraps simple Cargo commands, including through the standard [RTK](https://github.com/rtk-ai/rtk) hook |
| Claude Code | `rba init -g --claude` | Wraps Cargo in Bash and leaves approval to the client |
| Gemini CLI | `rba init -g --gemini` | Wraps Cargo in the shell and reports disk pressure after builds |
| GitHub Copilot CLI | `rba init -g --copilot` | Adds instructions for the agent to call RBA |
| OpenCode | `rba init -g --opencode` | Adds instructions to the user’s `AGENTS.md` |
| Other shell agents | `rba instructions` | Prints instructions to copy into your agent |

Review the hooks in your client and start a new session. Hooks recognize simple Cargo commands such as `cargo check` and `cargo test -p api`. Use `rba cargo` explicitly in scripts or when RTK skips a command.

## For coding agents

| Task | Command | How to use the result |
| --- | --- | --- |
| Preview local tests | `rba plan --json` | Read `reason` and `command`. With `scope=workspace`, null package lists mean **run all**. |
| Iterate on a change | `rba test --affected` | Check the exit code. `fresh` counts reused build artifacts. Tests still run. |
| Follow a requested test scope | `rba cargo test --workspace --locked` | Preserve the caller’s flags and run the project’s required CI checks. |
| Find existing code | `rba reuse --find normalize --json` | Review matching functions before extracting a shared helper. |
| Check free space | `rba storage --json` | Read `pressure`. Preview cleanup with `rba gc --json` and ask before applying it. |

## Disk use and sharing

- **Default policy** · RBA targets 20 GiB of managed caches and expires builds idle for 14 days. Active builds are protected. Existing native `target/` directories and Cargo downloads stay outside RBA cleanup.
- **Small disks** · Check usage with `rba status`. Open `rba ui` (in Chinese) to preview a stricter budget and set a free-space reserve. A build can temporarily exceed the budget.
- **Multiple projects** · Sharing is off by default. Use `rba share --root /path/to/trusted-projects` only for mutually trusted projects on the same machine. Eligible new builds can reuse dependencies. Run `rba share --off` to disable sharing.

Chinese guides · [Setup and removal](docs/getting-started.md) · [Reference](docs/reference.zh-CN.md) · [Measurements](docs/local-trial.md) · [Compatibility](docs/github-compatibility.md)

## License

RBA is source-available under the [MIT + NO CLAUDE License (MITNC-1.0)](LICENSE). Section 2 excludes Anthropic and the other parties it defines. Independent developers may choose their own tools under the conditions in Section 2(c).
