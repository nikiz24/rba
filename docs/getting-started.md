# Rust Build Assistant（RBA）共享与外部接入指南

RBA 是独立的命令行工具。使用它不需要给业务项目添加 Rust 依赖。**共享编译缓存的范围是同一台机器、同一个用户、同一份 RBA 配置下的可信项目。** 给同事或另一台机器使用时，使用同一版本的源码，在对方环境分别安装和构建。当前没有远程缓存服务。

[中文首页](../README.zh-CN.md) · [完整参考手册](reference.zh-CN.md) · [English](../README.md)

| 你要做什么 | 从哪里开始 |
| --- | --- |
| 本机已经安装，想让新项目共用缓存 | `rba share` 查看当前范围，见第 2 节 |
| 使用普通终端、其他 AI 工具或 CI | `rba cargo test`，见第 3 节 |
| 希望 rust-analyzer 复用命令行缓存 | `rba ide`，见[编辑器接入](#编辑器接入) |
| 把工具交给同事或在新机器使用 | 使用当前源码，见第 1 节 |
| 写功能前查重或找公共组件 | `rba reuse --json`，见[查找可复用的实现](reference.zh-CN.md#查找可复用的实现) |
| 公共库改动后找下游 | `rba consumers --json`，见第 4 节 |
| 想查看项目诊断、共享关系或回收预览 | 在项目中运行 `rba ui`，见[本机界面与诊断](reference.zh-CN.md#本机界面与诊断) |
| 想先看效果 | 安装后，在源码目录运行 `sh examples/check-sharing.sh` |
| 自动提醒 AI 磁盘变化 | 默认 `auto`，见[磁盘提醒](reference.zh-CN.md#ai-如何判断磁盘压力) |
| 让 AI 判断何时回收 | `rba storage --json`，见[按可用空间回收](reference.zh-CN.md#按可用空间回收) |
| 硬盘空间有限 | `rba storage` 查看策略，见[小硬盘模式](reference.zh-CN.md#小硬盘模式) |

## 1. 在新机器上安装

需要 Rust 和 Cargo 1.91 或更高版本，按变更选测另需 Git。跨项目共享目前要求 Unix 系统，且有 `/usr/bin/env`。已在 Linux x86_64 上验证。首次安装可能需要联网下载依赖。

从 [GitHub 仓库](https://github.com/nikiz24/rba) 获取源码。请使用支持 SHA-256 仓库的 Git，已验证 Git 2.47.3。已有本地副本时可在仓库内运行 `git pull --ff-only` 后重新安装。

```sh
git clone https://github.com/nikiz24/rba.git
cd rba
export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
```

只安装命令行工具时执行以下命令。它不会写入任何客户端配置。

```sh
cargo install --path . --locked --jobs 2
rba --version
```

**希望 Codex 自动接入**，可在源码目录直接执行 `./install.sh`。脚本安装命令并配置当前用户的 Codex 钩子。若已经安装了 CLI，可直接运行以下两条命令，先预览再配置。

```sh
rba init -g --codex --dry-run
rba init -g --codex
```

在 Codex 的 Hooks 设置中审核并信任 `rba hook session` 和 `rba hook codex`。已有标准 RTK 钩子时，第二项为 `rba hook codex --rtk`。重新打开会话，确保启动 Codex 的环境能在 PATH 中找到 `rba`。RTK 可选。

### 接入其他 AI 工具

已安装 RBA 时，每个客户端只需初始化一次。先加 `--dry-run` 查看目标文件和变更摘要，确认后去掉该参数。多种客户端可以共用一份 RBA 缓存策略。

```sh
rba init -g --claude --dry-run
rba init -g --gemini --dry-run
rba init -g --copilot --dry-run
rba init -g --opencode --dry-run
```

- [Claude Code](https://code.claude.com/docs/en/hooks#pretooluse-decision-control) 使用 `~/.claude/settings.json`，支持 `CLAUDE_CONFIG_DIR`。`SessionStart` 在 Rust 项目给出提示，`PreToolUse` 保留 Bash 的描述、超时和其余参数。RBA 不返回自动批准，Claude 的权限策略仍可能拒绝改写。
- [Gemini CLI](https://geminicli.com/docs/hooks/reference/) 使用 `~/.gemini/settings.json`。`BeforeTool` 只替换 `run_shell_command` 的命令字段。`AfterTool` 在工作目录明确时按需提供磁盘信息，`SessionStart` 提供 Rust 项目提示。超过 64 KiB 的事件跳过 RBA 解析，保留原始行为。
- [GitHub Copilot CLI](https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-custom-instructions) 使用 `~/.copilot/copilot-instructions.md`，支持 `COPILOT_HOME`。[OpenCode](https://opencode.ai/docs/rules/) 使用 `~/.config/opencode/AGENTS.md`，支持 `XDG_CONFIG_HOME`。两者只追加带标记的说明，能否调用取决于助手。若新建文件会遮住 OpenCode 继承的 `~/.claude/CLAUDE.md`，请把 `rba instructions` 的输出合并到现有规则。

完成配置后审核客户端的钩子并新开会话。可以让助手执行单条 `RBA_TRACE=1 cargo check` 验证自动接管。采用指令的客户端可检查实际命令是否带有 `rba`。卸载单个接入用原初始化命令加 `--uninstall`。请先卸载各接入，再卸载 CLI。

安装器仅编辑标准 JSON 和明确归属 RBA 的指令区块。遇到含注释的 JSON、符号链接文件、无法合并的 RTK 改写或已手动修改的区块时，先检查原文件，可改用 `rba instructions`。只有 Codex 支持 RTK 串接。对其他客户端已有的改写钩子，请避免重复配置。

### 验证安装

在 RBA 源码目录运行以下示例。脚本离线创建两组相同的应用和公共库，一组保留默认的私有缓存，一组启用共享。两组都从空缓存开始。退出时清理临时文件，保留用户设置。

```sh
sh examples/check-sharing.sh
```

查看 `app_b` 两行。私有模式是 `built common`，共享模式是 `reused common`。脚本核对 Cargo 的 `fresh` 标记，并确认每个应用运行了自己的测试。成功后显示 `PASS  app_b reused common`，随后输出的 `consumers` 包含 `app_a` 和 `app_b`。Codex 自动改写的验证方法见第 5 节。

## 2. 让本机多个项目共享

假设以下三个项目可以相互信任，且都位于同一父目录。

```text
projects/
├── common/
│   ├── Cargo.toml
│   └── src/lib.rs
├── app-a/
│   └── Cargo.toml
└── app-b/
    └── Cargo.toml
```

在 `projects` 目录执行一次。先用 `rba share` 查看现有设置，已经覆盖这些项目时无需重复配置。

```sh
rba share
rba share --root "$PWD"
```

每个 `RBA_HOME` 同时使用一个可信父目录，重新设置会替换旧值。该目录下的项目可能影响彼此使用的构建产物，只选择相互信任的项目。避免把陌生仓库、外部提交或所有用户的构建放进同一个共享目录。

如果两个应用本来就使用同一份本地库，它们的 `Cargo.toml` 中应已包含类似的声明。保留已有依赖声明即可。

```toml
[dependencies]
common = { path = "../common" }
```

第三方库也能复用，具体取决于 Cargo 判断的版本、feature、编译参数、工具链和目标平台等。两个项目最终的可交付文件仍分别放在各自的 `target` 中。

## 3. 选择入口

**已接入钩子的 Codex、Claude Code 或 Gemini CLI**。让 AI 在每个项目各自的工作目录中照常执行 `cargo check`、`cargo build` 或 `cargo test`。复合命令、脚本内部的 Cargo 调用、显式指定 `--target-dir` 等场景不会自动接管。

**普通终端或其他 AI 助手**。显式使用 `rba cargo`。以下命令从上例的 `projects` 目录发起，括号内的目录切换不影响当前终端。

```sh
(cd app-a && rba cargo test)
(cd app-b && rba cargo test)
rba status
rba consumers ./common --json
```

其他 AI 工具可以将以下说明放入统一的工具指令中，无需改动每个项目。

> 在 Rust 工作目录中使用 `rba cargo` 执行原命令，保留用户和 CI 指定的范围与参数。快速迭代直接用 `rba test --affected`，只需预览时用 `rba plan --json`。写新功能前可用 `rba reuse --find NAME --json` 找已有实现。需要跨项目查重时用 `rba reuse DIR1 DIR2 --json`，只把结果当作待复核的候选。修改公共库时用 `rba consumers --json` 查询已观察到的使用方，结果可能不完整。磁盘紧张或开始大型构建前，用 `rba storage --json` 刷新各分区读数。先核对吃紧的是哪个分区，按需执行返回的只读 `preview_command`。无需例行执行 `cargo clean`。

预览返回 `scope=packages` 时，`changed_packages` 表示直接改动，`selected_packages` 表示计划测试范围。返回 `scope=workspace` 时，包列表为 `null`，表示回退到完整工作区测试。AI 可以直接读取 `command` 的参数数组。判断测试是否通过以退出码为准，`fresh` 只说明编译结果复用。

**外部脚本或 CI**。把 `rba` 作为子进程调用，给出项目工作目录，保留命令退出码。若 CI 本来要求工作区锁定测试，可直接运行 `rba cargo test --workspace --locked`。使用固定的自托管执行器时，可以为同一信任范围设置独立且持久的绝对路径 `RBA_HOME`。临时执行器丢弃本地磁盘后，下次需要重新构建。不要把不可信任务接入可信缓存。

### 编辑器接入

如果命令行已经在使用 RBA，rust-analyzer 直接调用 Cargo 时可能在项目里再编译一份。接入是可选的，Codex 钩子不会改写编辑器启动的命令。先确认编辑器进程的 `PATH` 中有 `rba` 和 `cargo`。

1. VS Code 用户运行 `rba ide` 或 `rba ide --vscode`，将输出的两个键合并到工作区设置。其他 LSP 客户端可以用 `rba ide --lsp`，将输出合并到 rust-analyzer 的 `initializationOptions`。这些命令只打印 JSON。
2. 两个键分别配置构建脚本和保存检查。它们使用 `rba cargo check --workspace --all-targets --message-format=json`，构建脚本额外使用 `--keep-going`。保留 Cargo 原始 JSON 输出，避免使用会压缩输出的命令。具体选项见 [rust-analyzer 配置](https://rust-analyzer.github.io/book/configuration.html)。
3. 重启 rust-analyzer，保存一次 Rust 源文件。在相同环境中运行 `rba doctor -- cargo check --workspace --all-targets`，对比接入前后的构建目录。项目若已有原生中间产物，RBA 会继续沿用原目录。无需执行 `cargo clean`。
4. 要撤销接入，恢复原先两个键的值，之前没有配置过的键可以删掉，再重启 rust-analyzer。

**已经自定义过检查命令的项目请保留现有参数。** 生成的配置覆盖 rust-analyzer 的默认命令，检查整个工作区的所有目标。使用 Clippy、指定 feature、交叉编译或独立的 `cargo.targetDir` 时，不要假设这些配置会自动转成命令行参数。已有直接以 `cargo` 开头的 JSON 命令数组时，可在首项前加上 `"rba"` 并保留其余参数。若需要让编辑器使用独立目录以避免锁等待，保留原配置即可。

## 4. 公共库改动后怎么测

从 `projects` 目录运行以下命令。

```sh
(cd common && rba cargo test)
rba consumers ./common --json
```

- `consumers` 表示已观察到的直接或间接使用方。按任务范围分别到相关项目执行它们约定的测试。
- `unverified` 表示清单已变更或记录不足，需要进一步确认。重新在对应项目运行受管构建可刷新符合条件的记录。
- `scope` 为 `observed`。刚安装或项目尚未接入时可能返回空列表，无法据此排除其他使用方。

查询不会自动运行其他项目的代码。`rba test --affected` 只在当前 Cargo 工作区内选测。

## 5. 验证、排查和关闭

| 操作 | 如何判断 |
| --- | --- |
| `rba doctor -- cargo clippy -- -D warnings` | 预测指定命令会使用的目录，不执行检查。共享项目的 Clippy 缓存单独隔离，普通构建仍可共享 |
| `rba doctor --json` | 查看 `route` 和 `reason`。预计使用共享缓存为 `shared`，私有缓存为 `private`，沿用 Cargo 目录为 `native`，构建保护触发为 `blocked`，未找到清单为 `none` |
| `rba ui` | 在「共享关系」反查本地依赖的使用方。在「项目诊断」核对可信目录和预计构建目录 |
| `rba ui --export report.html` | 在没有桌面的机器上生成只读快照，不开放网络端口。文件包含绝对路径，避免直接提交到公开仓库 |
| `rba share` | 查看当前可信父目录。此命令只确认设置 |
| `RBA_TRACE=1 rba cargo check` | 在项目中查看是否出现 `using shared:`，或是否回退到独立目录 |
| `RBA_TRACE=1 cargo check` | 在已接入 Codex 的会话中作为单条命令执行，验证自动接入 |
| `rba status` | 查看 `shared:` 整组用量、独立缓存和未托管目录 |
| `rba gc --strict --json` | 一次性预览严格回收。查看 `trim_paths` 中的增量目录和 `remaining_over_budget_bytes` 中的剩余超额，不改变保存的策略 |
| `rba storage --alerts auto` | 在会话和构建命令之间按压力变化提醒。用 `always` 查看每次读数，`off` 关闭提醒 |
| `rba storage --reset` | 恢复默认空间策略，保留提醒、缓存和共享目录设置。已有环境变量仍然生效 |
| `rba gc` | 预览可回收内容，无需定期手动执行 |
| `rba share --off` | 关闭跨项目共享，保留现有缓存和 Codex 钩子 |
| `rba init -g --codex --uninstall` | 移除 RBA 的 Codex 接入，恢复由它接管的标准 RTK 条目 |

遇到 Cargo 输出 `Blocking waiting for file lock`，可以在另一个终端运行 `rba doctor -- cargo check`，或在「项目诊断」里查看并发提示。JSON 中 `cache_busy` 为 `true` 时，预计使用的受管目录正被占用或受保护。为 `false` 时，本次检查没有发现占用。原生路径、无法判断等情况返回 `null`。这是整个目录的即时状态，不保证某条命令一定会等待。共享目录内并发使用同一 profile 可能排队，通常等当前构建结束即可。无需删除锁文件或清理缓存。

安装或升级 RTK 后，若发现 Codex 有两条 Bash 改写钩子，可用 `rba init -g --codex --dry-run` 核对，再执行 `rba init -g --codex`。仅合并可识别的标准独立条目。带自定义参数的冲突需要人工核对。RTK 不改写的命令也不会经由这条链路进入 RBA。需要稳定的原始输出时直接使用 `rba cargo`。

如果只有部分项目出现 `shared:`，先检查是否存在原生中间产物或独立受管缓存，RBA 会优先复用它们。自定义 Cargo 配置、编译器包装器、显式目标目录、多包工作区、Git 依赖、同名库指向不同路径等情况也可能触发隔离。无需为了接入而删除旧缓存。详见[共享规则](reference.zh-CN.md#几个项目共用一个库)和[本机验证](local-trial.md#7-跨项目复用)。
