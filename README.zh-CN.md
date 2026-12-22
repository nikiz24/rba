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

## Rust 核心与移动端、前端构建

**从应用仓库根目录开始**，即使 Rust 工程在子目录里也可以使用。

```sh
rba plan --apps --json                   # 确定优先验证哪些端
rba status --apps --json                 # 统计已存在的本地输出目录
rba guard --apps --peak-mib 2048 --temp-peak-mib 256 --dry-run --json
```

只改 Web 源文件时，计划把 Web 验证排在前面。改动 Rust 核心时，检测到的所有客户端都列为优先验证。计划只调整建议顺序，保留项目要求的全部 CI。自定义布局可能无法自动识别。

预检不执行构建、不占用预算。示例为独立临时盘估计 256 MiB，临时目录与项目同盘时使用较大的 2 GiB 估计值。真正启动前会重新检查。

大型构建结束前可能已经释放临时文件。想知道运行期间最低还剩多少空间，用 `observe` 包裹项目原有命令。多个 AI 可能同时启动大型构建时，再用 `guard` 协调启动。

```sh
events=$(mktemp -d)
rba observe --events-file "$events/web.jsonl" -- pnpm run build
rba observe --json -- ./gradlew assembleDebug
rba guard --peak-mib 2048 --min-free-mib 1024 --wait-secs 60 -- xcodebuild build
rba status --json --path web/node_modules --path android/app/build
```

AI 读取结果时，建议给 `observe` 或 `guard` 加上 `--events-file`。文件中每行只有一条 RBA JSON 事件，子命令的输出和退出码保持原样。每次运行都要在已有目录里使用新文件名，创建失败或检测到文件大小上限不足以写入初始摘要时，不会启动子命令。运行中磁盘仍可能写满，即使构建成功也要检查最终摘要是否存在。单独使用 `--json` 时，事件仍会和构建日志共用标准错误流。

示例为每个检测到的文件系统预留 **2 GiB 新增峰值**，同时保留 **1 GiB 空闲**。若其他任务已预留这部分空间，最多等待 60 秒。请按实际项目调整。Unix 上只有共用 `RBA_HOME` 的 `guard` 任务参与协调，其他进程仍能写盘。两个包装命令均不主动清理、不重定向 Cargo，外部统计目录始终只读。

<details>
<summary>给 AI 的使用建议</summary>

- 使用 `--apps` 时，`plan` 列出建议验证项和已存在的输出路径，`status` 按需统计目录大小，`observe` 和 `guard` 加入这些目录所在的文件系统。自定义输出位置用 `--path` 补充。可运行[跨端验证示例](examples/check-apps.sh)。
- 预检返回 0 也要查看标准输出中的 `can_start`。空间不足时为 `false`，读数不完整时为 `null` 且退出码为 2。根据 `roles`、`active_peak_bytes` 和 `shortfall_bytes` 决定是否暂缓并行任务。
- 从实际调用目录运行 `rba doctor --json -- cargo check --manifest-path rust/Cargo.toml`。默认使用原生路径。需要私有缓存时，为诊断和 `rba cargo` 同时设置 `RBA_MANIFEST_PRIVATE=1`。显式目录覆盖、已有原生产物等情况仍可保留原生路径。
- 从 `rba.disk_summary` 读取 `complete` 和各卷的 `min_bytes`、`max_drop_bytes`。读数包含其他进程的写入，短时尖峰可能漏采。拒绝启动时 `guard` 发出 `rba.guard_refused` 并返回 2。嵌套调用请分配不同的事件文件。预检结果只写入标准输出。
- GC 预览中的 `selected_bytes` 表示选中文件的逻辑长度。用 `estimated_reclaimable_bytes` 查看扣除外部硬链接后的分配块估算，未知时为 `null`。回收后重新读取实际余量。
- 缺少 Git 基线时，用 `rba plan --changes-json changes.json --json` 预览完整变更清单对应的 Rust 测试范围。保留应用和 CI 测试。用 `rba reuse --nested --find normalize --json` 查找内联模块函数和简单的 `impl` 方法。

详见[磁盘监测与并发构建](docs/reference.zh-CN.md#监测与协调跨端构建)。

</details>

[Unix 资源调度与受信检查](docs/guard-and-pool.zh-CN.md)介绍并发和内存预算、冷暖磁盘预估、分阶段计时及显式离线检查。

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
