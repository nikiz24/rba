# RBA · Rust Build Assistant

[![Rust 检查](https://github.com/nikiz24/rba/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/nikiz24/rba/actions/workflows/ci.yml)
[English](README.md) · [一次接入](#一次接入) · [日常推荐用法](#日常推荐用法) · [磁盘空间](#磁盘空间) · [共享演示](#共享演示) · [MITNC-1.0](#许可证)

**用一份预算管理多个 Rust 项目的编译缓存，让 AI 根据每次改动选择要测的包。**

Cargo 负责判断哪些代码需要重编。RBA 负责统一回收各项目的闲置缓存，换仓库时不用再提醒 AI 清理。它还可以根据 Git 改动缩小本轮测试范围，让相互信任的项目复用编译好的依赖。无需常驻进程或逐个配置项目。

| 你遇到的问题 | RBA 怎么处理 | 实测效果 |
| --- | --- | --- |
| 磁盘快满了，又怕清完要全部重编 | 只清增量数据就能达标时，保留编译好的依赖 | [用 RBA 自身测试](docs/local-trial.md#16-缓存回收与复测)，临时预算 96 MiB，缓存从 **138.8 降到 83.3 MiB**。源码不变，重建时 21 个产物全部复用。 |
| 只改一个包，AI 每次都跑整个工作区 | 主动选测时，覆盖改动的包及依赖它的包 | [四包工作区](#日常推荐用法)里，改 `cli` 包只测 **1 个包**，改公共库测 **3 个包**。 |
| 两个项目反复编译同一批依赖 | 开启共享后，让 Cargo 复用兼容的产物 | [两个本地应用](docs/local-trial.md#7-跨项目复用)使用独立缓存时合计占用 87.66 MiB，开启共享后降到 **52.94 MiB**。 |

以上是本机样本。经常切换仓库或维护多包工作区时，RBA 最有用。若只有一个包、已有 `target/` 且磁盘空间充足，直接用 Cargo 可能就够了。

## 一次接入

需要 Rust 和 Cargo 1.91 或更高版本，以及支持 SHA-256 仓库的 Git。已在 Linux 验证。**使用 Codex** 时推荐一次安装 CLI 和用户级钩子。只装命令行工具可将最后一行换成 `./install.sh --cli`。

```sh
git clone https://github.com/nikiz24/rba.git
cd rba
./install.sh --codex
```

在 Codex 里审核钩子后新开会话，照常让 AI 跑 `cargo check` 或 `cargo test`。RBA 自动接管支持的命令，可以串接标准 [RTK](https://github.com/rtk-ai/rtk) 钩子。**只有主动选测才会缩小测试范围。**

<details>
<summary>接入 Claude Code、Gemini CLI、Copilot CLI、OpenCode，或配置已安装的 RBA</summary>

确认 `PATH` 中可以找到 RBA 后，每个客户端执行下表中的一条命令即可。`rba init` 加 `--dry-run` 预览变更，加 `--uninstall` 撤销接入。

| 客户端 | 接入命令 | 接入方式 |
| --- | --- | --- |
| Codex | `rba init -g --codex` | 自动钩子，可选 RTK |
| Claude Code | `rba init -g --claude` | Bash 钩子，权限由客户端判断 |
| Gemini CLI | `rba init -g --gemini` | Shell 钩子和磁盘提醒 |
| GitHub Copilot CLI | `rba init -g --copilot` | 用户级指令 |
| OpenCode | `rba init -g --opencode` | 用户级 `AGENTS.md` |
| 其他助手 | `rba instructions` | 打印可复制的指令 |

</details>

## 日常推荐用法

建议先用默认设置。在自己的 Rust 项目运行 `rba doctor -- cargo check` 预览构建目录。结果为 `private` 或 `shared` 时，缓存由 RBA 管理。`native` 表示沿用原有 Cargo 目录。

如果工作区有 `codec` 包和锁文件，**可以把这段任务直接交给 AI**。

> 修复 `codec` 的解析问题。每轮修改后用 `rba test --affected` 验证。交付前运行 `cargo test --workspace --locked`，报告失败用例。日常缓存清理交给 RBA。

**自己在终端操作时**，按开发阶段选择命令。

```sh
rba cargo check                     # 编码时检查
rba test --affected                 # 改动后验证
rba cargo test --workspace --locked # 交付前按项目要求全测
```

**想先确认测试范围时**，运行 `rba plan`。假设包之间的依赖关系是 `cli → service → codec`，另有第四个独立的包。下表每行都是相对 `HEAD` 的一次独立改动。

| 改动文件 | `rba plan` 预览的命令 |
| --- | --- |
| `cli/src/lib.rs` | `cargo test -p cli` |
| `codec/src/lib.rs` | `cargo test -p cli -p codec -p service` |
| `Cargo.lock` | `cargo test --workspace` |

要把分支上已提交的改动也算进去，可用 `rba test --affected --base origin/main`。选测按默认特性计算，范围不明确时回退到整个工作区。交付前仍需执行项目要求的 CI 检查。

<details>
<summary>给 AI 和脚本的使用指引</summary>

- 用 `rba plan --json` 读取命令和原因。`scope=workspace` 时包列表为 null，表示整个工作区都要测。
- 以退出码判断成败。`fresh` 统计复用的编译产物，测试仍会执行。
- 新增函数前，在包目录执行 `rba reuse --find normalize --json`。把 `normalize` 换成要找的函数名，先检查有没有可复用的实现。

</details>

## 磁盘空间

默认预算是**所有受管构建合计 20 GiB**，缓存闲置满 14 天后到期。构建结束后按需维护，保护正在使用的缓存。已有的原生 `target/` 目录和 Cargo 下载缓存不在回收范围内。

| 目标 | 推荐操作 |
| --- | --- |
| 让 AI 判断磁盘压力 | `rba storage --json` 读取剩余空间，无需扫描缓存。钩子默认在压力变化时提醒。 |
| 查看空间花在哪里 | `rba status` 查看占用，`rba ui` 打开本机中文界面。 |
| 确认能回收什么 | `rba gc --json` 只预览。AI 手动执行 `rba gc --apply` 前应先征得同意。 |
| 试用更小的预算 | `RBA_MAX_MIB=4096 rba gc --strict` 预览 4 GiB 预算的影响，不保存设置，也不删除文件。 |

确认预览合适后，用 `rba storage --strict --max-mib 4096` 保存。严格模式会在构建结束后检查预算，最近使用过的缓存也可能被清理。构建中可能临时超出预算。用 `rba storage --reset` 恢复默认限制。

## 共享演示

在 RBA 仓库根目录运行[离线对照脚本](examples/check-sharing.sh)。脚本创建临时项目，分别跑两个应用自己的测试，读取 Cargo 的 `fresh` 标记确认依赖是否复用。你原来的设置保持不变。

```console
$ sh examples/check-sharing.sh
private  app_a  built common
private  app_b  built common
shared   app_a  built common
shared   app_b  reused common
```

共享**默认关闭**。只有同一台机器上相互信任的项目才适合共享。首次构建前运行 `rba share --root /path/to/trusted-projects`，符合条件的新项目即可复用依赖。已有私有缓存或原生构建的项目沿用原有布局。用 `rba share --off` 关闭。

[接入与卸载](docs/getting-started.md) · [完整参考手册](docs/reference.zh-CN.md) · [本机实测](docs/local-trial.md) · [项目兼容性](docs/github-compatibility.md)

## 许可证

本项目采用 [MIT + NO CLAUDE 许可证（MITNC-1.0）](LICENSE)，源代码公开可读。第 2 条将 Anthropic 及条款列明的其他主体排除在授权范围之外。第 2(c) 条说明了独立开发者如何自行选择工具。
