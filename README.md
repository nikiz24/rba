# Rust Build Assistant · RBA

RBA 帮助 AI 编程助手复用 Cargo 编译产物、选择本轮测试、在空间紧张时回收闲置缓存。接入一次即可用于多个 Rust 项目。默认不启用跨项目共享，无需后台进程。

## 安装一次

需要 Rust 和 Cargo 1.91 或更高版本，按变更选测还需要 Git。先安装命令行工具，再按使用的客户端选择一项接入。安装命令本身不会修改 AI 配置。

```sh
git clone https://github.com/nikiz24/rba.git
cd rba
./install.sh --cli
rba --version
rba init -g --codex --dry-run
```

| 客户端 | 用户级接入命令 | 工作方式 |
| --- | --- | --- |
| [Codex](https://learn.chatgpt.com/docs/hooks) | `rba init -g --codex` | 钩子改写简单 Cargo 命令，可串接标准 RTK 钩子 |
| [Claude Code](https://code.claude.com/docs/en/hooks#pretooluse-decision-control) | `rba init -g --claude` | Bash 钩子改写命令，权限交给客户端判断 |
| [Gemini CLI](https://geminicli.com/docs/hooks/reference/#beforetool) | `rba init -g --gemini` | 执行前改写 shell 命令，执行后按需提示磁盘压力 |
| [GitHub Copilot CLI](https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-custom-instructions) | `rba init -g --copilot` | 添加用户级指令，由助手主动调用 RBA |
| [OpenCode](https://opencode.ai/docs/rules/) | `rba init -g --opencode` | 添加用户级指令，由助手主动调用 RBA |
| 其他能运行 shell 的工具 | `rba instructions` | 打印一段可复制的指令，不写文件 |

每条 `init` 命令都可加 `--dry-run` 预览，或加 `--uninstall` 撤销。确认客户端的 PATH 中有 `rba`，按提示审核钩子后新开会话。具体文件、权限和限制见[接入指南](docs/getting-started.md#1-在新机器上安装)。

仓库采用 SHA-256 对象格式。本机测试的 Cargo 1.100.1 无法用 `cargo install --git` 直接克隆，请先用 Git 获取源码。希望同时接入客户端时将 `--cli` 换成表中的客户端参数，例如 `./install.sh --claude`。无参数时沿用 Codex。脚本会清掉安装用的临时构建目录。已在 Linux 上验证 Rust 和 Cargo 1.91.0、1.100.1，以及 RTK 1.4.0。

**RTK 负责压缩输出，RBA 负责管理编译缓存和选择测试范围。** 双方可在 Codex 中配合。其他客户端只使用 RBA 自己的接入方式。

在 Codex 的 Hooks 设置或 CLI 的 `/hooks` 里审核并信任 `rba hook session` 和 `rba hook codex --rtk`（未接入 RTK 时为 `rba hook codex`），然后新开会话。[尚未信任的钩子会被跳过](https://learn.chatgpt.com/docs/hooks#review-and-trust-hooks)，仅看到初始化成功不足以证明自动接入已生效。无需修改已有项目或日常终端的 Cargo。普通代理不额外输出日志。若缓存目录不可写，命令仍沿用原始路径。以下命令用于显式选测和检查状态。

| 需求 | 命令 | 行为 |
| --- | --- | --- |
| 在浏览器中看空间和共享关系 | `rba ui` | 按需打开本机界面，支持预览和保存预算 |
| 排查项目走哪条构建路径 | `rba doctor` | 预测当前项目的构建目录并解释原因，支持 `--json` |
| 让编辑器和命令行复用编译结果 | `rba ide` | 输出 [rust-analyzer 配置](docs/getting-started.md#编辑器接入)，只打印，不修改设置 |
| 看本轮应该跑哪些测试 | `rba plan` | 输出依据和 Cargo 命令，加 `--json` 返回参数数组 |
| 测工作区里尚未提交的改动 | `rba test --affected` | 选包、执行测试，报告复用和重编译的目标 |
| 测整个开发分支 | `rba test --affected --base origin/main` | 以指定版本与 HEAD 的共同祖先为基线，包含本地改动 |
| 执行指定范围 | `rba cargo test --workspace` | 保留原有范围、参数和退出码 |
| 让可信项目共享编译缓存 | `rba share --root /absolute/path` | 一次设置一个可信父目录，`rba share` 查看，`rba share --off` 关闭 |
| 写新函数前查已有实现 | `rba reuse --find normalize --json` | 按函数名片段返回文件、起止行和函数名 |
| 找适合抽成公共组件的代码 | `rba reuse ./app_a ./app_b --json` | 查找改名或改排版的重复实现，只给出待复核的位置 |
| 公共库改动后找使用方 | `rba consumers [DIR] --json` | 只读列出已观察的直接和间接使用方，以及需要重新确认的项目 |
| 控制 AI 的磁盘提醒 | `rba storage --alerts auto` | 默认按压力变化提醒。可选 `always` 和 `off`，与清理策略独立 |
| 快速判断磁盘压力 | `rba storage --json` | 查看项目、受管缓存、Cargo 和临时目录所在分区，不扫描文件 |
| 磁盘告急时按可用空间回收 | `rba gc --aggressive --json` | 默认只预览。按一次性目标选择空闲受管缓存，详见[按可用空间回收](#按可用空间回收) |
| 看磁盘花在哪里 | `rba status` | 列出受管缓存、可用空间、预算缺口和非受管目录。支持 `--json` |
| 为小硬盘设置预算 | `rba storage` | 查看当前策略，见[小硬盘模式](#小硬盘模式) |
| 看可以回收什么 | `rba gc` | 只预览，`rba gc --apply` 执行相同策略 |
| 调试代理差异 | `rba bypass cargo check` | 直接调用原生 Cargo |

## 本机界面与诊断

在想检查的项目目录中运行 `rba ui`，也可以用 `rba gui`。页面随二进制一起安装，无需 Node.js、额外服务或项目配置。日常 Cargo 命令不会启动界面。

- **空间概览**显示各项目和共享组的占用、闲置时间与回收计划。点击项目可查看实际路径。点开「非受管」才会统计 Cargo 下载目录及当前标准布局的 `target`，切换页面或搜索会复用本次结果。点「刷新」重新读取数据。
- **共享关系**可以从项目查本地依赖，也可以从依赖反查使用方。数据来自 RBA 已观察的清单，过期和无法确认的记录单独显示。是否复用编译产物由 Cargo 判定。
- **项目诊断**解释普通构建预计使用的目录。只想看当前项目时，运行 `rba doctor --json`。其中 `cache_busy` 表示当前受管目录是否被占用或保护。它不编译、不登记共享关系，也不扫描整个缓存。实际命令参数、环境以及其他进程可能改变结果。验证 Codex 钩子和实际接管情况见[排查指南](docs/getting-started.md#5-验证排查和关闭)。

要检查具体命令，在 `rba doctor --` 后写原命令。诊断只预测 RBA 的处理方式，既不启动构建，也不执行后面指定的程序。示例中的第二个 `--` 及后续参数仍属于 Clippy。

```sh
rba doctor -- cargo check
rba doctor -- cargo clippy -- -D warnings
rba doctor --json -- cargo test -p api --profile ci
```

硬盘空间紧张时，点「空间策略」，填写严格预算和最低可用空间，**先预览，再确认保存**。预览与 `rba gc` 共用回收算法。保存只更新同一 `RBA_HOME` 的策略，下一次受管构建会按设置执行检查。页面没有删除缓存的操作。若需立即回收，请先在相同环境运行 `rba gc`，核对后执行 `rba gc --apply`。环境变量覆盖预算、严格模式或最低可用空间时，页面禁止改写保存值。并发修改设置后需重新预览。

| 用法 | 范围 |
| --- | --- |
| `rba ui` | 仅监听本机 `127.0.0.1` 的随机端口。打开默认浏览器，终端保留会话 |
| `rba ui --no-open` | 在终端打印本机地址，手动用同一机器的浏览器打开。地址含临时密钥，请勿转发 |
| `rba ui --export report.html` | 生成可离线搜索和切换视图的只读快照，包含非受管目录统计。不会开启端口、保存密钥或覆盖已有文件。文件含项目路径与依赖信息，分享前请检查内容 |

右上角电源按钮可立即结束会话，终端也可按 Ctrl+C。收到关闭标签页通知后，服务等待约 3 秒以允许刷新重连。浏览器没有发送通知时，服务在最后一次有效请求约 5 分钟后退出。页面不会轮询，长时间只查看时会保留最后的数据。见[本机验证](docs/local-trial.md#9-本机界面与开销)。

## 手动接入与卸载

如需先预览 Codex 配置，可分步安装。

```sh
cargo install --path . --locked
rba init -g --codex --dry-run
rba init -g --codex
```

确保本地 Codex 的 PATH 能找到 `rba`。重启会话后按客户端提示审核钩子。预览只打印目标路径和变更摘要，省略现有配置内容。正式初始化修改 `$CODEX_HOME/hooks.json`，默认位置为 `~/.codex/hooks.json`。重复初始化不会重复添加条目。它不会改写项目文件、全局 Cargo 配置、AGENTS.md 或系统的 cargo 可执行文件。

[Codex 的钩子](https://learn.chatgpt.com/docs/hooks)可以在会话开始时提供上下文，在命令执行前改写输入。RBA 用两个事件分工。

- `SessionStart` 在当前目录或其祖先含有 Cargo.toml 时，提示助手如何选测和查找可复用的实现，并按[磁盘提醒设置](#ai-如何判断磁盘压力)提供必要的空间信息。会话启动时不扫描 Rust 源码或缓存目录。
- `PreToolUse` 仅接入能明确解析的单条 Bash 命令，支持 `cargo check/build/test/clippy/run`。例如 `cargo test -p api` 会变成 `rba cargo test -p api`。命令前可保留简单的 Cargo、RBA 配置和链接库路径，例如 `LIBRARY_PATH="$PWD/target/native" cargo test --locked`。支持的变量见[钩子代码](src/hooks.rs)，值限简单字面量或以 `$PWD/` 开头的路径，可加双引号。

支持简单的带引号参数，例如 `cargo test --features "one two"`，以及 `RUST_BACKTRACE=1 cargo test`。钩子保留原始引号和参数。复合命令、重定向、命令替换、显式工具链和脚本内部调用不由 RBA 自动接管。`--target-dir`、`--manifest-path` 和 `--config` 等显式选项继续使用原生目录。

已有标准 [RTK Codex 钩子](https://github.com/rtk-ai/rtk/blob/develop/hooks/codex/README.md)时，初始化将 `rtk hook codex` 原位替换为 `rba hook codex --rtk`。同一事件的多个钩子可能并行运行，所以这里只保留一个改写入口。RBA 先调用 RTK，只对它明确允许并改写成简单 `rtk cargo …` 的命令再加一层代理。RTK 拒绝、报错或返回非 Cargo 改写时保留原响应。若 RTK 返回空响应，RBA 可以为支持的构建补充纯提示，保留原命令和权限决定。在 RTK 1.4.0 的本机验证中，`cargo run` 没有被改写，需要明确使用受管缓存时可执行 `rba cargo run`。重装 RTK 后如果多出独立的标准钩子，重新执行 `rba init -g --codex` 会合并可识别的重复项。建议先用 `--dry-run` 查看结果。

简单命令显式要求 Cargo JSON、详细输出、静默模式、列出测试或查看测试打印时，RBA 保留原始输出。其他普通命令仍使用 RTK 压缩。需要把结果传给脚本或管道时，可明确使用 `rba cargo check --message-format=json`，避免其他工具处理数据流。

```text
AI 发出 cargo test --workspace
  → RTK 返回 rtk cargo test --workspace
  → RBA 返回 rba rtk cargo test --workspace
  → RBA 选定中间目录，RTK 调用 Cargo 并压缩输出
```

**选测需要明确意图。** 即使启用了钩子，现有的 `cargo test` 和 `cargo test --workspace` 也不会被静默缩减。助手在日常迭代中可以主动使用 `rba test --affected`。需要运行项目约定的 CI、完整回归或特定 feature 组合时，仍执行原命令。

自定义 RTK 条目与 RBA 链同时存在且无法确认归属时，初始化或卸载会保留原配置并退出，先核对自定义项。卸载时先执行 `rba init -g --codex --uninstall`，再执行 `cargo uninstall rba`。这会移除 RBA 钩子并恢复由它接管的标准 RTK 条目，保留缓存。自定义钩子、其他配置来源或后续重装 RTK 时，先检查预览，避免重复接管。

## 哪些测试值得跑

假设工作区有四个包，`cli` 调用 `service`，`service` 调用 `codec`，另有独立的 `other`。

| 改动 | 日常迭代命令 | 原因 |
| --- | --- | --- |
| 仅改 `codec/tests/parsing.rs` | `cargo test -p cli -p codec -p service` | 测试入口也可能被其他文件作为模块引用，按包和调用方选测 |
| 改 `cli/src/main.rs` | `cargo test -p cli` | 没有其他包依赖 cli |
| 改 `codec/src/lib.rs` | `cargo test -p cli -p codec -p service` | 改动可沿依赖关系传到两层调用方 |
| 改 `Cargo.lock`、`Cargo.toml`、构建脚本、共享输入或无法归属的文件 | `cargo test --workspace` | 仅凭路径无法限定影响范围 |

如果 Cargo 声明的测试或其他目标入口跨包、含符号链接或归属不明，RBA 会跑完整工作区。若入选和未入选的包都可到达某个启用了特性的依赖，也会回退到工作区，以免选包改变 [Cargo 的特性合并结果](https://doc.rust-lang.org/cargo/reference/resolver.html#features)。这项检查偏保守，可能多跑一些测试。

默认对比 HEAD 与当前工作树，包含已暂存、未暂存、未被忽略的新文件和删除。重命名按删除和新增处理。有 `Cargo.lock` 且只改动仓库根下 `src/` 或 `tests/` 的 Rust 文件时，先用 `cargo metadata --no-deps` 确认工作区成员。若只有一个包，直接运行该包的默认测试，省去跨平台依赖解析。

需要追踪调用方时，通过 [Cargo metadata](https://doc.rust-lang.org/cargo/commands/cargo-metadata.html) 离线读取锁定的依赖图，按包 ID 反向查找所有调用方，最后只选 workspace 成员。找不到 Git 基线、工作区根与 Git 根不同、所需的依赖图不可用或没有差异时，回退到工作区测试并解释原因。计划阶段不主动联网补依赖，执行阶段遵循 Cargo 的常规行为。

供 AI 或脚本使用的 `rba plan --json` 返回 `command` 参数数组和 `reason` 说明。`scope` 为 `packages` 时，`changed_packages` 是直接改动的包，`selected_packages` 还包括受影响的工作区成员。为 `workspace` 时，两个包列表为 `null`，应执行完整工作区测试。直接运行 `rba test --affected` 已包括选测决策，无需先单独查询计划。

这是快速反馈策略。跨包 `include!`、运行时文件读取、外部服务、忽略的文件及自定义测试框架可能存在未声明的关系。默认 feature 下的 [cargo test --workspace](https://doc.rust-lang.org/cargo/commands/cargo-test.html) 也不能覆盖所有平台和 feature 组合。自动选测最小范围为包。确定只需一个测试入口时，可显式执行 `rba cargo test -p codec --test parsing`。

## 哪些缓存值得留

| 内容 | 复用与回收规则 |
| --- | --- |
| Cargo 下载的 crate 和 Git 依赖 | 多个项目沿用同一个 Cargo home。RBA 只统计大小。[Cargo 自带的全局回收](https://doc.rust-lang.org/cargo/reference/config.html#global-caches)负责过期下载缓存 |
| 依赖的编译产物、增量数据、测试二进制 | 使用 [Cargo 的独立 build-dir](https://doc.rust-lang.org/cargo/reference/build-cache.html)。同一工作区反复使用同一目录，具体可复用性由 Cargo 和 rustc 判断 |
| 可交付文件和旧项目已有的 target | 首次接入时优先复用已识别的原生中间产物。旧 target 始终由项目管理，RBA 不迁移或回收它 |
| 测试运行结果 | 每次运行选中的测试。编译命中不代表测试通过 |

若还没有受管构建目录，RBA 会先检查默认 `target/debug` 和 `target/release` 中的构建锁、依赖目录和增量目录。有原生编译产物时原地复用，`rba status` 标为 `unmanaged`。只有元数据文件或最终输出时仍建立受管目录。已有私有受管目录继续使用。显式传入 `--profile`、`--target` 或设置 `CARGO_BUILD_TARGET` 时，也会探测对应目录，不遍历整棵 `target`。仅由配置文件指定的平台、自定义目标文件和非常规布局仍可能无法识别。

RBA 通过 [Cargo 的命令行配置](https://doc.rust-lang.org/cargo/reference/config.html#command-line-overrides) 仅为本次调用设置 `build.build-dir`。程序内部执行的普通 `cargo clean` 不会因此继承受管目录。`rba cargo clean` 也不会清空受管缓存，回收策略见下文。

默认缓存路径为 `${XDG_CACHE_HOME:-$HOME/.cache}/rba/v1/<缓存标识>/build`。私有缓存标识包含工作区路径、工作区成员及已识别的本地路径依赖的目录身份。原路径换成另一个项目或替换依赖目录时会重新构建，旧缓存按原策略回收。常规编辑、切换分支本身不会创建新目录。升级前仅按路径识别的私有缓存不会直接复用，首次构建可能额外占用空间。

同一目录内覆盖文件并保留旧时间戳时，Cargo 仍可能判断错误。需独立验证时可设置全新的 `CARGO_TARGET_DIR`。显式设置目标目录、已有分离布局、Cargo 未提供可验证的目录信息或缓存不可写时，沿用原始路径。手工运行的原生 Cargo、IDE 以及未被接管的命令可能另建一份中间产物。

`rba test --affected` 从 [Cargo JSON 的 compiler-artifact.fresh](https://doc.rust-lang.org/cargo/reference/external-tools.html#json-messages) 读取本次实际复用状态。它输出目标名和构建单元计数。同一目标存在不同编译模式时可能同时出现在两组中。修改工具链、feature、profile、目标平台或编译选项，都可能触发重编译。修改代码需要跑测试时可以直接选测，纯类型检查才用 [cargo check](https://doc.rust-lang.org/cargo/commands/cargo-check.html)，避免固定串行执行 check、build、test。

## 查找可复用的实现

写新功能前可以按函数名片段查找已有实现。准备抽取公共库时，可以找两个包中相同或改过名字的函数。

```sh
rba reuse --find normalize --json
rba reuse ./app_a ./app_b --json
rba reuse --observed --json
```

- 不传目录时只看最近的 `Cargo.toml` 同级的 `src/`。虚拟工作区请显式传入成员包目录。`--observed` 加入可信目录内已有有效依赖记录的项目及本地路径依赖。不会搜索整个可信目录、启动 Cargo、写入索引或修改项目。
- 只查文件顶层具名函数，跳过 `main`、方法、内联模块和宏展开。`--find` 按名称区分大小写查子串。分组模式忽略函数名、可见性、注释、排版和外部属性，保留参数、返回类型、限定符和函数体的词法单元。跳过识别到的测试入口和不足 10 个词法单元的短函数体，花括号也计入长度。
- 结果仅含位置和统计。先看 `scope`、`incomplete`、`truncated` 和 `unverified_projects`。空结果只说明本次范围内没有命中。`review_required` 始终为真。相同函数可能使用不同的常量或特性，需先比较调用方、依赖、错误行为和边界测试。
- 每次最多读取 32 个包的 256 个源码文件，共 4 MiB，单文件不超过 256 KiB。最多返回 12 项，每组展示 6 个位置。`--find` 会跳过不含查询片段的文件的词法分析，发现第 13 个结果后立即停止并标记截断。遇到上限时可按目录拆分。目录入口含符号链接会被拒绝，源码树中的链接会跳过。

确认多个项目确实需要同一行为后，优先复用已有库。需要新增公共 crate 时先保留各项目原有的行为测试，逐一切换为路径依赖并分别验证。再用 `rba consumers ./common --json` 核对已观察到的使用方。可在源码根目录运行 `cargo test --locked --test cli reuse::` 查看[完整示例和边界测试](tests/cli/reuse.rs)。

## 几个项目共用一个库

例如 `app-a` 和 `app-b` 都通过 `path = "../common"` 引用同一份源码。若这几个项目可以相互信任，在它们的共同父目录执行一次设置。

```sh
rba share --root "$PWD"
rba share
```

此后在 Codex 中照常运行 `cargo test`。RBA 让符合条件的项目使用同一份 Cargo 中间产物，最终输出仍在各项目自己的 `target`。无需改清单或运行常驻服务。Cargo 负责判断依赖是否可复用，版本、feature、profile、目标平台、编译选项或工具链不同都可能导致重编。共享目录中的构建可能互相等待。

**只选可信目录。** 共享目录下的项目可以影响其他项目会使用的构建产物。设置保存在 `RBA_HOME/v1/share-root`，新设置会替换之前的目录。运行 `rba share --off` 关闭共享并保留原缓存。切换设置后首次构建可能重新编译。已有原生中间产物或已有独立受管构建目录的项目继续原地复用，RBA 不搬迁旧目录。

- 当前支持有 `/usr/bin/env` 的 Unix 系统，优先接入默认布局的独立单包项目。RBA 为每个工作区提供一个指向该程序的独立路径，通过 [Cargo 的 build.rustc-workspace-wrapper](https://doc.rust-lang.org/cargo/reference/config.html#buildrustc-workspace-wrapper) 分开同名工作区的产物哈希。其他依赖由 Cargo 正常编译。
- 通过离线 `cargo metadata --no-deps` 读取本地依赖，跟踪传递路径。共享组内同名的本地依赖绑定到首次使用的源码路径和目录身份。整目录替换会触发私有构建。两个应用各自还有其他依赖时，仍可复用同一目录中的公共库。路径冲突、越出可信目录、Git 依赖、多包工作区、自定义包装器、Cargo 配置或无法确认的清单会保守回退。清单中包含源替换、成员声明等关键字时，注释也可能触发回退。
- **Clippy 检查单独隔离。** 对原本可以共享的项目，Clippy 使用每个工作区独立的受管目录，避免它自己的编译器包装器导致同名项目误用另一个项目的检查结果。首次检查可能多编译一份依赖。该目录计入预算，普通构建仍然共享。
- **临时使用编译器包装器。** 对符合共享条件的项目，RBA 保留现有的 `RUSTC_WRAPPER`、`RUSTC_WORKSPACE_WRAPPER` 和相应的 `CARGO_BUILD_*` 环境变量，按工作区和包装器配置隔离缓存。不同配置首次使用可能重编，空间计入预算。去掉临时变量后，普通构建仍可复用原共享缓存。已有的私有目录保持原样。
- `rba status` 以 `shared:` 显示整组占用。组内任一项目构建时都会保护同一个缓存，整组只计一次预算。活跃组可能长期保留已不再使用的个别产物。项目目录中的最终文件始终由项目管理。

公共库改动后，在库目录执行 `rba consumers --json`。也可以显式传入目录。

```sh
rba consumers ./common --json
```

`consumers` 是 RBA 已观察到的直接和间接使用方，按清单声明计算，可能包含未启用的可选依赖。`unverified` 里的项目缺少有效记录或清单已变更，应另行确认。查询不会遍历整个代码目录、启动其他项目或运行测试。没有接入过的项目不会出现。先测公共库，再在任务范围内测试使用方。跨独立工作区的测试仍需分别发起，`rba test --affected` 的选测范围仍限于当前工作区。

[跨项目复用实测](docs/local-trial.md#7-跨项目复用)记录了共享本地库、部分重叠依赖以及同名项目的结果。

## 资源开销

- **并发**。默认布局且没有 Cargo 配置文件时，每条受管命令的 Cargo 并行任务数最多为 2，标准测试线程默认也最多为 2。已有 `-j`、`--jobs`、`CARGO_BUILD_JOBS`、父级 jobserver 或项目配置优先。尊重显式测试线程设置。此策略降低编译峰值，可能延长冷编译时间。它并不限制整台机器的 CPU、内存或多个会话的总并行度。
- **重复构建**。首次使用 Cargo 确认目录，缓存布局校验值和本地包目录列表。后续检查目录身份、本地包清单、祖先清单、工具链文件及环境，无需遍历源码。输入改变时重新确认。对不超过 64 KiB 的自包含 Cargo 配置，校验文件内容后可复用先前确认的标准布局。遇到 include、转义、目录设置、符号链接或无法核实的配置时重新查询 Cargo。任何 Cargo 配置文件都会禁用跨项目共享和并行默认值。选测不缓存完整的依赖图，也不跳过已选测试。启用共享后另存本地清单声明的依赖路径。
- **选测**。干净工作树或非 Rust 变更可以直接返回工作区计划。需要依赖图时流式读取必要字段，一次构建反向索引。选测和实际构建共享同一次查询得到的路径信息。
- **诊断**。默认只在主动执行 `rba status`、`rba gc` 或使用 `rba ui` 读取数据时同步统计。严格模式会在受管命令退出后同步检查预算。没有轮询、常驻进程或构建输出日志。

### AI 如何判断磁盘压力

接入钩子后，RBA 在 Rust 会话启动时读取文件系统余量。Codex 和 Claude Code 还会在支持的构建执行前检查，Gemini CLI 在收到构建结果后检查。默认使用 `auto`，空间充足时不反复报告数字。压力升高、降低或最紧张的位置改变时，AI 会收到简短提示。恢复正常后告知一次。无需后台进程或定时轮询。

| 用户级设置 | 效果 |
| --- | --- |
| `rba storage --alerts auto` | 默认模式。按压力变化提示，恢复默认时使用 |
| `rba storage --alerts always` | 会话开始及每次支持的构建都提供读数 |
| `rba storage --alerts off` | 关闭钩子的磁盘检查与提醒，保留手动查询、预算、构建保护和自动回收 |

通过钩子的上下文把提示送给 AI，保留 Cargo 的输出和退出码。可识别单条 `cargo check/build/test/clippy/run`、相应的 `rba cargo` 和 `rba test --affected` 命令。带行内环境变量、显式目录覆盖、复合脚本和超过 64 KiB 的事件可能跳过提醒。普通终端、没有接入钩子的 AI 工具和正在运行的长编译不会收到持续更新。需要最新读数时用 `rba storage --json`，不调用 Cargo、不遍历缓存、不写文件。

自动模式最多记录 32 个活跃告警的会话和状态摘要。记录位于 `RBA_HOME/v1/active-alerts-v1`，不保存命令、路径、原始会话 ID 或磁盘历史。正常状态无需创建记录。并发事件、会话恢复、缺少会话 ID 或记录不可写时可能重复提醒。提醒不授予删除权限，不自动启动激进回收。

- `alerts` 表示当前提醒模式。分区容量不超过 64 GiB 时，提前提醒线为容量的 20%，上限 8 GiB。如果配置了构建预留值，缓存分区还会在接近预留线时提前提醒，余量取分区容量的 5% 与 1 GiB 中较小的值。低于提前提醒线且尚未达到更紧张级别时，状态为 `watch`。例如同样剩 5 GiB，32 GiB 分区会提醒，900 GiB 分区默认保持安静。

- `locations` 分别列出受管缓存、当前工作目录、临时目录、Cargo home，以及环境变量显式指定的 target 和 build 目录。目录尚未创建时读取最近已有的祖先目录。快照没有解析项目 Cargo 配置。具体构建路径可用 `rba doctor --json -- cargo check` 核对。
- 每个位置都有 `available_bytes`、`total_bytes`、`watch_below_bytes`、`advisory_free_bytes` 和 `pressure`。同一分区的可用空间不能相加。Unix 上用 `same_filesystem_as_cache` 判断该位置与缓存是否在同一文件系统，无法确认时为 `null`。
- 低于分区容量的 10% 与 4 GiB 中较小的值时提示 `low`，低于 2% 与 1 GiB 中较小的值时提示 `critical`。缓存可用空间低于配置的预留值也提示 `critical`。阈值是调度建议，只有已配置的预留值会阻止受管构建。正常为 `ok`，读数不明为 `unknown`，有缺失时 `complete=false`。
- 顶层 `pressure` 给出最需要关注的状态。缓存分区是最紧张的位置、达到 `low` 或 `critical` 且目标有效时，`preview_command` 给出只读预览的参数数组。如果仅独立的临时分区吃紧，优先检查该分区。AI 可推迟非必要的并行构建，保留用户和 CI 指定的测试范围。

### 按可用空间回收

`rba gc --strict` 按缓存总量和闲置时间回收。如果其他程序占满磁盘，受管缓存可能还没超预算。这时可用 `--aggressive` 临时设定缓存分区应保留的可用空间，即使最近使用过的缓存也可入选。默认目标采用该分区的建议值与已配置预留值中的较大者。支持显式指定目标，例如希望总共留出 4096 MiB。

```sh
rba storage --json
rba gc --aggressive --min-free-mib 4096 --json
```

先看 `entries` 中的 `would-trim`、`would-remove`、`busy` 和 `estimated_shortfall_bytes`。最后一项表示按计划回收后预计仍缺多少字节。建议仅在回收代价可接受、任务允许时，为相同命令追加 `--apply`。执行时重新测量和选择，两个时刻的结果可能不同。此操作不保存策略，不改变后续构建的预算。目标已经满足时不删除任何缓存。

回收沿用归属校验、RBA 锁和 Cargo 锁。先处理遗留和过期缓存，增量数据足够时优先删增量，否则可能移除整个空闲受管构建目录，包括共享组。项目源码、项目自己的 `target`、Cargo 下载目录和其他程序的数据均不参与。移除整个缓存后下次可能重编。

执行时按初始缺口限制本轮选择，每次处理下一个空闲缓存前复查可用空间。稀疏文件、硬链接和并发写入可能导致实际释放量不足。以 `target_met` 和 `target_deficit_bytes` 查看实际结果。执行后仍未确认达标或回收不完整时返回 2，AI 应检查原因，避免循环删除。预览成功只表示完成了查询。

### 小硬盘模式

默认策略保护最近使用过的缓存。需要更紧的空间预算时，可先预览，再选择是否开启严格模式。以下示例为受管中间产物设置 4 GiB 总预算，要求构建前缓存所在分区至少有 2 GiB 可用。

```sh
RBA_MAX_MIB=4096 rba gc --strict
rba storage --strict --max-mib 4096 --min-free-mib 2048
rba storage
```

设置一次即可覆盖同一 `RBA_HOME` 下的项目和 AI 会话。保存配置不会立即删除数据。下一次受管构建结束时生效，也可以用 `rba gc` 预览、`rba gc --apply` 立即执行。运行 `rba storage --reset` 恢复默认策略，保留现有缓存和共享设置。

- **启动前**，可选的最低可用空间检查使用[当前用户可用的文件系统空间](https://docs.rs/fs2/latest/fs2/struct.FsStats.html#method.available_space)。不足时返回 2，提示查看回收计划。已有原生中间产物、自定义目标目录和显式绕过的命令继续由原工具管理。启用保护时，受管路径准备失败会报错，避免在项目里另建缓存。
- **退出后**，严格模式核对总预算，允许处理最近使用但没有构建锁的缓存。清理增量数据足以达标时，保留已编译的依赖和测试二进制。若某个缓存去掉增量数据后仍单独超过预算，优先处理它，避免连带清空更小的项目。共享组按一个缓存计算。严格模式的预览和手动回收会报告使用中缓存的占用与超额，暂不为这部分用量淘汰其他项目。最后一个构建退出后再检查。低于单个项目需要的预算可能导致每次都重编。
- **开销**，严格模式对本次构建重新计量。其他空闲项目可复用大小记录。预算可能超限时，先核实相关目录的实际大小，再决定是否移除。手动查询始终重新统计。构建和回收都会让对应的旧记录失效。
- **限制**，这是构建结束后的缓存预算。构建过程中用量可能临时超标，忙碌、权限错误或并发变更也可能延迟回收。最低可用空间只在启动前检查。需要写入阶段的硬上限时，应为受管目录单独配置文件系统配额或限容量卷。项目的 `target`、Cargo 下载和其他程序占用独立计算。

`rba status --json` 和 `rba gc --json` 适合 AI 和脚本读取。前者包含非受管目录，后者只看受管目录。重点关注 `managed_bytes`、`interrupted_bytes`、`remaining_over_budget_bytes` 和 `free_deficit_bytes`。`selected_bytes` 是预计或已选中的逻辑文件长度。可用空间以实际查询值为准，无法获取时为 `null`。若 `complete` 为 `false`，查看 `errors` 中未能统计或处理的路径。实际样例见[小硬盘验证](docs/local-trial.md#8-小硬盘验证)。

### 默认自动回收

1. 受管命令结束后检查上次维护时间。到期时启动一次独立任务，不等待目录扫描或删除完成。多个会话共享维护锁。成功完成后 24 小时内跳过维护，扫描中断时下一条命令可重试。没有闲置工作区时不遍历构建产物。若只有已过期和受保护的工作区，只扫描已过期的目录。扫描时每 512 个条目暂停 5 毫秒。
2. 构建持有工作区共享锁。清理只处理归属信息匹配、取得独占锁且时间未改变的目录。即使 RBA 被强制结束，仍会在测量和移走数据前检查 Cargo 的目录锁。锁被占用时跳过该缓存。最近使用时间以一小时为粒度更新，清理阈值额外留一小时余量，确保最近 24 小时使用过的目录受到保护。
3. 闲置满 14 天的工作区优先整目录回收。若剩余总量仍超过 20 GiB，先算出所有识别到的增量目录合计能腾出多少空间。足够时，按最久未使用的顺序仅清理这些增量数据，保留编译好的依赖和测试程序。仍不足时，才移除最老的闲置工作区构建目录，每处理一个就重新判断。回到预算内即停。活跃项目仍受保护。
4. 回收时先将选中的受管子目录改名，再释放工作区锁并删除。中断后遗留的 `.collect-<进程号>` 会计入总量，下一次回收优先处理。只识别归属校验通过的缓存目录下的真实子目录，跳过符号链接和正在使用的目录。大小按文件逻辑长度估算，硬链接、稀疏文件等会让实际释放空间与估算不同。默认预算是软限制，单个一直活跃的大项目仍可能增长。

`rba status` 列出每个工作区的总量和可识别的增量数据大小。`rba gc` 预览中，`would-trim` 后是拟清理的增量数据大小，`would-remove` 后是整个受管构建目录的大小。清掉增量数据后，无改动时仍可复用编译产物。下次编辑对应包时，rustc 需要重建增量数据，可能多花一些时间。除默认的 `debug/incremental` 外，还识别 `<profile>/incremental` 和 `<target>/<profile>/incremental`。实测 Cargo 1.100.1 使用 `.cargo-build-lock`。若该标记不存在，兼容 Cargo 1.91.0 的判断要求同级同时存在 `.cargo-lock` 文件、`deps` 和 `.fingerprint` 目录，均不接受符号链接。

在单个缓存中，优先减少涉及的 profile 数量。最后一个 profile 只需回收一部分时，RBA 会在已确认的 `incremental` 目录里按修改时间从早到晚选择完整的 crate 缓存，达到预算即停止。目录修改时间只能近似反映编译时间，命中缓存未必会更新它。若目录结构无法识别，仍按整个增量目录处理。不会逐个推测哪些依赖文件可以删除。

命令行、界面和 `rba gc --json` 的 `trim_paths` 会列出计划处理的相对路径。整项过期或增量不足以达标时仍可能移除整个受管构建目录。见[空间压力和并发验证](docs/local-trial.md#11-空间压力和并发验证)。

| 用户级环境变量 | 默认值 | 作用 |
| --- | --- | --- |
| `RBA_HOME` | 用户缓存目录下的 `rba` | 可指定独立的绝对路径 |
| `RBA_MAX_GIB` | `20` | 受管中间产物总预算，正整数 |
| `RBA_MAX_MIB` | 未设置 | 按 MiB 精确设置总预算，正整数。设置时优先于 `RBA_MAX_GIB` |
| `RBA_STRICT` | 关闭 | `1` 开启构建后预算检查，`0` 恢复近期保护。环境变量优先于已保存的对应设置 |
| `RBA_DISK_ALERTS` | `auto` | 设置在启动 AI 客户端的环境中。可用 `auto`、`always`、`off`，优先于已保存的提醒设置 |
| `RBA_MIN_FREE_MIB` | `0` | 最低可用空间，单位 MiB。设为 `0` 关闭启动前检查 |
| `RBA_MAX_AGE_DAYS` | `14` | 闲置过期天数，正整数 |
| `RBA_AUTO_GC` | 开启 | 设为 `0` 停用自动回收，包括严格模式的构建后检查。保留启动前空间检查和手动回收 |
| `RBA_JOBS` | `2` | 默认并行上限，`1` 更保守，`0` 恢复原生并行度 |
| `RBA_TRACE` | 关闭 | 设置为 `1` 查看代理在准备缓存或调度维护时遇到的错误 |

## 本机测量

[分级回收实测](docs/local-trial.md#6-分级回收)记录了两种项目的磁盘收益、回收后实际复用的编译单元和再次编辑的成本。

[完整 sysinfo 项目复测](docs/local-trial.md#5-完整项目复测)验证了 Codex 自动接入、改一行后复用 604 个编译单元并只重编 1 个、模拟闲置后自动回收约 1.70 GiB。下面是较早的代理开销测试。

两版均为 release 构建。在同一临时单包项目预热 3 次后交替运行，记录墙钟时间中位数。命令测试直接调用 RBA，不含 Codex 会话和 RTK 过滤。原生 `cargo check -q` 在同一轮为 19.7 毫秒。

| 测量项 | 优化前 | 优化后 |
| --- | ---: | ---: |
| 热缓存 `rba cargo check -q`，25 次 | 39.1 ms | 21.4 ms |
| 无变更 `rba plan`，15 次 | 24.7 ms | 5.0 ms |
| 改动一个源文件后重复 `rba test --affected`，10 次 | 83.7 ms | 64.8 ms |
| 可执行文件大小 | 925 KiB | 697 KiB |

另外用模拟的 2,000 个包、6.6 MB 的 Cargo metadata JSON 测量 `rba plan`。以本地文件代替 Cargo 子进程生成数据，使用 GNU time 记录最大 RSS，约从 51 MiB 降至 7 MiB。这反映了选测解析的开销，不代表 rustc 或真实项目的峰值内存。

## 验证与后续方向

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo test --locked affected_finds_transitive_regression_and_reuses_compilation -- --nocapture
```

[集成测试](tests/cli.rs)会创建临时工作区并隔离 Codex 配置、Cargo home 和 RBA 缓存。本机四包示例中，首次选测编译了 6 个构建单元，第二次复用全部 6 个，三个包的测试依然执行。随后人为引入一个行为变化，单跑 codec 通过，选测识别出了 cli 的失败。该示例验证决策逻辑，不代表实际项目的加速比例。

[跨项目测试](tests/cli/sharing.rs)覆盖了同名项目、并发接入、公共库变更和同名异源隔离。[双版本与编辑器验证](docs/local-trial.md#10-双版本与编辑器验证)记录了真实诊断、磁盘占用和复测命令。[AI 入口验证](docs/local-trial.md#12-ai-入口和-cargo-兼容性)涵盖 Codex 改写、RTK 输出和测试范围。

[GitHub 项目兼容性](docs/github-compatibility.md)记录了 itoa、memchr、serde_json 和 ripgrep 的实测范围。[独立评审](docs/pre-release-review.md)保留过期测试误报的复现条件。[上线检查](docs/release-readiness.md)列出了复验命令和发布前待办。
