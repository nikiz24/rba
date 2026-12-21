# GitHub Rust 项目兼容性与性能对照

本轮先比较原生 Cargo 和 RBA 的行为，再看时间与磁盘。最重要的修复是隔离 Clippy 的检查目录。另有两项性能改动，一项减少带配置项目的重复元数据查询，另一项避免小硬盘上整组丢弃可用的编译产物。

## 设计依据

| 调研对象 | 对 RBA 的影响 |
| --- | --- |
| [Cargo 缓存目录](https://doc.rust-lang.org/cargo/reference/build-cache.html)及[包装器配置](https://doc.rust-lang.org/cargo/reference/config.html#buildrustc-workspace-wrapper) | 保持项目最终输出位置。中间目录属于 Cargo 内部实现，不逐个猜测并删除依赖文件。只对已识别的增量目录做局部回收。 |
| [Clippy 的启动代码](https://github.com/rust-lang/rust-clippy/blob/master/src/main.rs)与 [sccache](https://github.com/mozilla/sccache) | Clippy 设置自己的工作区包装器。RBA 通常通过包装器路径区分同名工作区，因此 Clippy 需要单独隔离。已有编译器包装器仍由用户控制。 |
| [ripgrep 的目标平台配置](https://github.com/BurntSushi/ripgrep/blob/15.1.0/.cargo/config.toml)和 [uv 的别名、环境与平台选项](https://github.com/astral-sh/uv/blob/main/.cargo/config.toml) | 存在配置文件时仍由 Cargo 处理设置。允许复用小型、自包含配置下已经核实的标准布局。保留项目并行度，不加入跨项目共享。 |
| [Tokio](https://github.com/tokio-rs/tokio/blob/master/Cargo.toml)与 [Serde](https://github.com/serde-rs/serde/blob/master/Cargo.toml) 的工作区 | 两者都使用本地依赖来源覆盖，工作区还包含测试或辅助包。继续使用私有构建目录，显式包和测试范围原样交给 Cargo。 |
| [cargo-cache](https://github.com/matthiaskrgr/cargo-cache)和 [cargo-sweep](https://github.com/holmgr/cargo-sweep) | 区分下载目录、编译中间产物和最终文件。只在受管目录内执行回收。保留预览和独立的执行步骤，不引入额外服务。 |

以上是源码和文档调研。实际编译的项目、版本和范围列在下一节。没有给 Tokio、Serde 主仓库、uv 和 sccache 做全量构建或性能排名。

## 实际对照

Linux x86_64，Rust/Cargo 1.100.1，RTK 1.4.0。使用 GitHub 的固定源码快照、隔离的 Cargo home 和临时 RBA 缓存。提前获取本机平台依赖，源码不带锁文件时在临时副本中生成。构建期间离线，使用相同的锁文件、2 个构建任务和 2 个测试线程。开发和测试 profile 的调试信息均设为 0。原生对照为各仓库单独指定临时目标目录。RBA 管理中间产物，最终输出留在各临时项目中。

分别执行下列 Cargo 参数及对应的 `rba cargo` 命令。表格中前 9 组命令还添加了 `--locked --message-format=json`。逐项核对进程退出码、测试名称与结果，以及 `rg --version` 的程序输出。每组耗时不作为测试等价的依据。

| GitHub 项目 | Cargo 参数 | 两条路径的结果 |
| --- | --- | --- |
| [itoa 1.0.19](https://github.com/dtolnay/itoa/tree/9339ca99a43c550b5ee36e2afe524d1c90413461) | `test --test test` | 11 项通过 |
| [memchr 2.8.4](https://github.com/BurntSushi/memchr/tree/9a179612d1a534ccd33546b9b21b44cc4ab3dfa6) | `test --lib` | 142 项通过 |
| memchr | `check --no-default-features` 及加上 `--features alloc` | 两组均成功 |
| [serde_json 1.0.157](https://github.com/serde-rs/json/tree/fb0e0849a5f39efdf2847519d762fd130ec9f290) | `test --test map --features preserve_order` | 4 项通过 |
| serde_json | `test --test regression --features raw_value,arbitrary_precision` | 14 项通过 |
| [ripgrep 15.1.0](https://github.com/BurntSushi/ripgrep/tree/15.1.0) | `test -p globset --lib` | 279 项通过 |
| ripgrep 15.1.0 | `build -p ripgrep --bin rg` 和 `run -p ripgrep --bin rg -- --version` | 构建成功，版本输出一致 |
| [ripgrep 16.0.0](https://github.com/BurntSushi/ripgrep/tree/16.0.0) | `test --locked -p ripgrep --test integration` | 整个集成测试目标 385 项通过 |
| ripgrep 15.1.0 额外对照 | `test --locked -p ripgrep --test integration -- json::` | 两边均为 1 项通过、8 项失败，退出码 101 |

四个仓库的前九组命令及 16.0.0 的集成测试合计 **835 项通过**，不重复计入单独跑过的 16.0.0 JSON 子集。最后一行的失败对照单独保留。测试覆盖所列范围，每个仓库仍有其他平台、配置和测试目标未测。

**如何判断旧版本失败的原因。** [15.1.0 测试工具](https://github.com/BurntSushi/ripgrep/blob/15.1.0/tests/util.rs#L175-L184)从当前测试程序位置推算 `../rg`。本机 Cargo 把测试程序放进更深的构建目录，两条路径都报找不到文件，失败用例相同。[16.0.0 测试工具](https://github.com/BurntSushi/ripgrep/blob/16.0.0/tests/util.rs)先读取 `CARGO_BIN_EXE_rg`，在相同工具链下通过。RBA 不伪造目录或修改仓库源码来掩盖这个差异。

## 兼容性修复

1. **Clippy 同名项目误报。** 建立两个同名同版本的本地库，第二个库含 `n + 0`，源文件时间早于第一次检查。先检查正常库，再运行 `cargo clippy -- -D clippy::identity_op`。原生返回 101，旧版 RBA 和旧版经 RTK 都返回 0。新版两条入口均返回 101。符合共享条件的项目多出一个独立的 Clippy 缓存，纳入预算和回收。普通构建继续共享。已有原生或私有目录的项目沿用原路径。见[回归测试](../tests/cli/sharing.rs)。
2. **程序参数。** 旧版对非 UTF-8 的 Linux 文件名会在参数解析时崩溃。新版本用操作系统原始参数调用 Cargo。带字节 `0xff` 的参数原样传到程序。另测了 `--` 后看似 Cargo 选项的参数和自定义退出码 37。
3. **原生目录。** 显式指定 `--profile`、`--target` 或环境变量 `CARGO_BUILD_TARGET` 时额外检查对应的原生中间产物。通过 `rba doctor -- cargo ...` 可先查预计路径。显式目录、配置覆盖、其他 Cargo 子命令保持直接转发。见[兼容性测试](../tests/cli/compat.rs)。

## 热构建开销

三条路径各预热两次，再轮换顺序各执行 24 次。测量包含进程启动、Cargo 和 JSON 输出读取，不含 Codex、RTK、浏览器或网络。旧版为本次升级前的本机二进制。记录每次 Cargo 的 `compiler-artifact.fresh`。所有测量轮次均完整复用。

| 项目与命令 | 原生中位数 / P90 | 旧版中位数 / P90 | 新版中位数 / P90 |
| --- | ---: | ---: | ---: |
| ripgrep 15.1.0 `build -p ripgrep --bin rg`，41 个单元 | 42.56 / 50.85 ms | 67.26 / 73.56 ms | 46.30 / 52.93 ms |
| itoa `check --lib`，1 个单元 | 30.06 / 38.60 ms | 31.57 / 32.55 ms | 31.58 / 32.99 ms |

两条命令均带 `--locked --message-format=json`。ripgrep 新版比旧版中位数低约 31%，仍比原生多 3.74 ms。主要变化是稳定配置下省去一次 Cargo 元数据查询。小项目 itoa 的新旧中位数接近。另一轮 ripgrep 的三组中位数为 42.08、65.56、44.28 ms。不能据此推断冷编译或所有项目的加速比。

顺序构建 itoa、memchr、serde_json 时，serde_json 首次执行 map 测试的 59 个单元中有 19 个被 Cargo 判定可复用，独立原生目录为 0 个。再次执行前九组命令时，RBA 记录的所有单元均已复用，测试依然执行。

## 活跃共享组的小硬盘实验

单独建立共享组，给 release 打开增量编译，禁用自动回收以便在相同初始状态比较。依次运行 itoa 的 `check --lib`、memchr 的默认检查、关闭默认 feature、额外开启 alloc、release、指定 x86_64-unknown-linux-gnu 目标和关闭默认 feature 的 release 检查。全部使用离线锁定依赖。预算特意设在只清默认 debug 还不够的位置。

| 指标 | 结果 |
| --- | ---: |
| 7 种配置完成后的逻辑大小 | 41,401,126 B |
| 临时严格预算 | 22 MiB |
| 旧版预览 | 整组回收 41,401,126 B |
| 新版预览及执行 | 清理两个增量目录，23,462,477 B |
| 再次统计的逻辑大小 | 17,938,649 B |
| 临时缓存所在 tmpfs 的实际分配量，含管理记录 | 34,906,112 → 15,929,344 B |
| 再次运行 7 种组合 | 每次均为 1 个单元，全部复用 |

新版保留了 release 增量数据，清理 `debug/incremental` 与 `x86_64-unknown-linux-gnu/debug/incremental`。实际分配量来自 `du -sB1`，不等于文件逻辑长度。未修改用户的预算。此次测量只验证没有改源码时的复用，编辑后的重编成本仍需单独测量。具体边界见[空间策略回归测试](../tests/cli/storage.rs)。

## 后续验收

每次调整共享、选测或回收逻辑，都先用相同源码和工具链比较原生行为。优先检查原生失败而 RBA 成功、执行了其他项目的测试、丢失参数或改写用户路径。遇到不一致时先缩小接管范围，再定位差异。后续验证见[上线检查](release-readiness.md#后续验证)。
