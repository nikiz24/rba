# RBA · Rust Build Assistant

[![Rust 检查](https://github.com/nikiz24/rba/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/nikiz24/rba/actions/workflows/ci.yml)
[English](README.md) · [快速开始](#快速开始) · [接入助手](#接入助手) · [给编程助手的指引](#给编程助手的指引) · [MITNC-1.0](#许可证)

**RBA 根据 Git 改动选出需要测试的 Rust 包，自动回收闲置的编译缓存。** 你和编程助手可以跨会话复用编译产物，无需常驻进程，也不用逐个项目配置。

假设工作区有四个包，其中三个的依赖关系是 `cli → service → codec`，第四个包与它们无关。改动 `codec` 后，先看看哪些包需要测试。

```console
$ rba plan
rba: vs HEAD, changed codec + transitive consumers (default features)
cargo test -p cli -p codec -p service
```

`rba plan` 对比工作树与 `HEAD`，只预览测试命令，**`rba test --affected` 才执行**。无法判断影响范围时，RBA 会选中整个工作区。明确指定的 `cargo test --workspace` 始终按原范围运行。

## 快速开始

已在 Linux 上验证，需要 Rust 和 Cargo 1.91 或更高版本。请用支持 SHA-256 仓库的 Git 克隆源码。

```sh
git clone https://github.com/nikiz24/rba.git
cd rba
./install.sh --cli
rba --version
```

请确认 Cargo 的 bin 目录已加入 `PATH`。`--cli` 只安装命令行工具，保留现有助手配置。想同时接入 Codex，可将安装命令换成 `./install.sh --codex`。

在仓库根目录运行[示例脚本](examples/check-sharing.sh)，验证第二个项目能否复用首个项目编译的依赖。脚本使用临时项目，保留现有共享设置。

```console
$ sh examples/check-sharing.sh
...
PASS  app_b reused common
```

回到自己的 Rust 项目，先用 `rba doctor -- cargo check` 看编译产物会放在哪里，再执行 `rba cargo check`。需要与原生 Cargo 对照时，运行 `rba bypass cargo check`。

## 接入助手

每个客户端执行一条命令即可。`rba init` 加 `--dry-run` 预览用户级配置变更，加 `--uninstall` 撤销接入。

| 客户端 | 接入命令 | 接入效果 |
| --- | --- | --- |
| Codex | `rba init -g --codex` | 自动接管简单 Cargo 命令，可串接标准 [RTK](https://github.com/rtk-ai/rtk) 钩子 |
| Claude Code | `rba init -g --claude` | 通过 Bash 钩子改写命令，权限由客户端判断 |
| Gemini CLI | `rba init -g --gemini` | 通过 shell 钩子改写命令，构建后按需提醒磁盘压力 |
| GitHub Copilot CLI | `rba init -g --copilot` | 添加用户级指令，引导助手主动调用 RBA |
| OpenCode | `rba init -g --opencode` | 将调用指令写入用户级 `AGENTS.md` |
| 其他能执行 shell 的助手 | `rba instructions` | 打印一段可复制的指令 |

在客户端审核钩子后新开会话。钩子能识别 `cargo check`、`cargo test -p api` 等简单命令。在脚本中，或遇到 RTK 跳过的命令时，请显式调用 `rba cargo`。

## 给编程助手的指引

| 任务 | 命令 | 如何判断结果 |
| --- | --- | --- |
| 预览测试范围 | `rba plan --json` | 读取 `reason` 和 `command`。`scope=workspace` 时包列表为 null，表示**整个工作区都要测**。 |
| 本地迭代 | `rba test --affected` | 根据退出码判断成败。`fresh` 统计复用的编译产物，测试仍会运行。 |
| 按要求运行测试 | `rba cargo test --workspace --locked` | 保留用户指定的参数，交付前执行项目要求的 CI 检查。 |
| 查找已有实现 | `rba reuse --find normalize --json` | 先核对匹配函数的行为，再决定是否提取公共组件。 |
| 检查剩余空间 | `rba storage --json` | 查看 `pressure`。用 `rba gc --json` 预览，手动执行清理前先征得同意。 |

## 磁盘与共享

- **默认策略** · 受管缓存预算为 20 GiB，闲置满 14 天的构建缓存到期回收。正在使用的缓存受保护。已有的原生 `target/` 目录和 Cargo 下载缓存由原工具管理。
- **小硬盘** · 运行 `rba status` 查看占用。打开 `rba ui` 预览更严格的预算并设置最低可用空间。构建过程中可能短暂超出预算。
- **多个项目** · 默认关闭共享。仅当同一台机器上目录内的项目相互信任时，才使用 `rba share --root /path/to/trusted-projects`。符合条件的新构建可以复用依赖。用 `rba share --off` 关闭共享。

[接入与卸载](docs/getting-started.md) · [完整参考手册](docs/reference.zh-CN.md) · [本机实测](docs/local-trial.md) · [项目兼容性](docs/github-compatibility.md)

## 许可证

本项目采用 [MIT + NO CLAUDE 许可证（MITNC-1.0）](LICENSE)，源代码公开可读。第 2 条将 Anthropic 及条款列明的其他主体排除在授权范围之外。第 2(c) 条说明了独立开发者如何自行选择工具。
