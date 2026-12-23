# Unix 上的资源调度与受信检查

[English](guard-and-pool.md)

这些能力需要显式启用。试用时建议用本地磁盘上的**新私有目录**，将 `RBA_HOME` 设为不含符号链接的绝对路径。目录应支持文件锁，所有参与者应使用同一版本。旧客户端无法执行新增的预算规则。无需安装常驻服务或更改全局 Cargo 配置。

## 为一次任务申请完整预算

```sh
export RBA_HOME="$(pwd -P)/.rba-trial"
rba limits --jobs 4 --memory-mib 6144
rba guard --peak-mib 1024 --jobs 2 --memory-mib 2048 --exclusive writerA --dry-run --json
rba guard --peak-mib 1024 --jobs 2 --memory-mib 2048 --exclusive writerA \
  --wait-secs 60 --export-jobs --events-file run-1.jsonl --lifecycle --trace-id run-1 \
  -- cargo check --locked
```

- `limits` 查看设置。传入新设置会整体替换两项上限，`limits --reset` 取消限制。变更要求没有活动或排队的任务。已设上限但单次调用未声明用量时，该维度按全部额度计算。作业数和内存都由调用方估算，操作系统仍允许进程超出估算值。
- 共享同一可写资源的任务应约定相同的 `--exclusive` 标识，独立任务使用不同标识。预览会列出申请量、可用量、上限和 `blocked_by`。上限为 null 表示未配置，`complete=false` 表示未能可靠判断。
- 磁盘、作业数、内存和互斥条件一起判断。等待时不占用执行额度。竞争同一预算时优先放行较早请求，遇到正在占用的互斥标识时，其他独立请求可继续。单纯磁盘不足时轮询，建议通过 `--wait-secs` 限制等待时间。等待者退出后，失去锁的票据立即失效，后续登记会清理残留文件。
- 嵌套任务继承父预留标识。最外层需声明所有路径、硬性下限和预算上限。同级任务合计不能超过父任务额度，全局只记一次。子任务不能额外申请其他互斥标识或缓存任务。标识只供合作进程协调。
- `--export-jobs` 需要配合 `--jobs` 使用。已有显式并发参数、环境作业数或作业服务器设置时保留原值。其他情况下才传入 `CARGO_BUILD_JOBS`。请让申报额度与子工具实际设置一致。

## 用成功记录验证缓存

```sh
rba guard --peak-mib 2048 --min-free-mib 1024 --warm-peak-mib 256 \
  --task local-check --cache-marker .ready --fingerprint inputs-v1-toolchain-v1 \
  --margin-mib 64 --dry-run --json
```

将预览参数换成 `-- COMMAND ...` 即可运行。调用方负责在缓存真正就绪后发布标记文件，并在输入、工具链、配置或缓存语义变化时更换指纹。RBA 无法自动判断这些变化。标识只使用 1 至 128 个 ASCII 字母、数字、点、下划线或短横线，请勿传入敏感信息。

上次必须成功且采样完整。本次会核对普通单链接文件、路径、上级目录身份、文件元数据、指纹和卷集合。排队时持续复核，条件变化按冷预算重新判断。放行后到启动前若标记再次变化，拒绝本次启动。失败或采样不完整会使成功记录失效。最低剩余空间、独立临时卷预算和存储策略仍然生效。运行期间请保证数据和标记稳定，文件检查无法阻止不受协调的进程修改数据。

`resources.cache` 给出档位、原因和与 `volumes` 顺序一致的分卷历史。每卷分档保留最近 16 次完整、未检测到重叠的成功样本，至少两次后才给出最大降幅加安全余量的建议。`drop_minus_peak_bytes` 表示卷级可用空间最大降幅减去预留值。`volume_overlap` 只能识别参与预留的其他任务，卷上仍可能存在外部写入或采样遗漏。建议不会自动修改预算。`guard` 不清理缓存。

任务历史保存在 `reservations/history/`，与活动预留和排队票据分开。预检只读，兼容新旧路径。没有活动任务时，每次登记最多迁移 64 条可识别的旧记录。若同一任务在两处都有记录，RBA 会拒绝该次请求。请让所有参与者使用同一版本。重复构建沿用稳定的 `--task` 名称，变化的输入放在 `--fingerprint` 里。

## 读懂阶段耗时

每次运行单独指定新事件文件。`--lifecycle` 记录 `rba.received`、`rba.admitted`、`rba.child_started` 和 `rba.child_exited`。最后的 `rba.disk_summary` 用单调时钟分别记录预检、等待、启动、执行、收尾和总耗时，分项取整可能造成几毫秒差异。拒绝和启动失败时 `child_ms` 为空。写入异常不会重跑子命令，读取时应检查终止记录是否存在。

关联标识只进入事件流。开启阶段事件后隐藏路径、命令和环境值。兼容原有格式的普通 JSON 和只读预览可能含有路径。

## 检查受信工作区

```sh
rba pool trust /physical/workspace-a /physical/workspace-b /physical/helper
rba pool check --manifest-path /physical/workspace-a/Cargo.toml --target-dir /physical/output-a
rba pool check --manifest-path /physical/workspace-a/Cargo.toml \
  --manifest-path /physical/workspace-b/Cargo.toml \
  --manifest-path /physical/workspace-a/Cargo.toml --diagnose --group-independent
rba pool trust --off
```

`trust` 每次替换完整清单，请列出每个工作区根及每个外部路径依赖包的根目录。只授权愿意在本机执行的代码和工具链，构建脚本和过程宏仍会执行。活动检查期间不能更改清单，关闭授权后已有中间产物仍受常规存储策略管理。

- 入口固定为 Cargo 1.91 及以上的 `cargo check --offline --locked --workspace --lib`，默认关闭增量编译单元。支持 `--features LIST`、`--all-features`、`--no-default-features` 和 `--target TRIPLE`。需要已有锁文件和本地依赖。Cargo 从命令所在目录查找配置，有效配置超出空行或注释、编译器或包装器被替换、输出重定向冲突、依赖来源或身份无法核实时拒绝执行，返回原因码及退出码 2。`--private` 同样执行校验，使用独立中间目录。
- 可指定工作区或成员清单。输出目录按工作区分开，单条请求可指定 `--target-dir`。共享中间目录使用写锁和托管缓存。每个工作区有独立的编译器包装器路径，外部本地包名只绑定到一个已核验的路径和目录身份。Cargo 决定兼容性。常规代理和交付构建保持原有行为。
- 每次尝试输出一行 JSON，列出原始序号、路由、状态、命中与重建数、本地命中数、元数据耗时、写锁等待和耗时。锁等待仅指 RBA 写锁，Cargo 内部等待另计。批次遇到首个失败就停止。编译失败保留 Cargo 退出码，如需完整错误文本，请在独立目录运行对应 Cargo 命令。
- 仅在 `--diagnose` 下从 Cargo 诊断中统计编译器信息缓存命中和未命中次数，无法读取时为 null。原始日志不会输出。批次内多次出现产物全命中但探测未命中时，会提示比较私有目录或分组策略。RBA 不读写编译器内部探测缓存文件。
- 每批最多 64 项，默认按输入顺序执行。仅在没有依赖次序或优先级约束时使用 `--group-independent`。相同清单按首次出现顺序分组，结果保留原始序号。分组能减少切换包装器的次数，仍可能慢于已预热的私有目录。存在先后依赖时应按顺序分批调用。
- 需要统一资源准入时，使用 `guard` 包住检查命令。同一池的写入者应约定相同的 `--exclusive` 标识，以免抢占作业额度后才等待写锁。

## 冷检查共享与私有快照

`pool check --adaptive` 从共享池开始。在 macOS 上首次成功后，持有两把写锁时通过文件系统写时复制为同一工作区生成私有快照，原子发布。包装器和输出目录身份保持一致。不会硬链接可变文件、执行整树字节复制或编辑编译器内部文件。`snapshot=unavailable` 表示未能创建快照，后续继续使用共享池。常规共享和显式私有模式保持原行为。

已有快照时使用私有写锁。Linux 等无法创建快照的系统也可以通过 `--adaptive --partition-toolchain` 复用已验证的共享检查路由。结果中的 `decision=shared_route_cached` 和 `metadata_cached=true` 表示跳过了重复的元数据解析。Cargo 每次都会执行。请查看退出码、`fresh` 和 `rebuilt` 判断本次构建结果和产物复用情况。

只有静态成员、默认特性的工作区根清单符合条件。RBA 会复核受信组、工具链分区、包目录身份、各清单、锁文件、环境及目标路径。上级目录存在 `Cargo.toml`、写锁争用、输入不明确或外部依赖可能继承其他工作区配置时，会重新调用 Cargo 解析。若原本独立的包加入了未授权的工作区，检查会在编译其他成员前停止。

强制私有检查和自适应快照分开存放。升级前无法区分来源的旧分区目录仍由常规 GC 管理，首次检查可能重建部分产物。统计多个目录的文件大小时可能重复计入克隆块。

`--cargo-json` 透传 Cargo 原生消息流，`--human` 保留普通编译日志。两者均将路由信息写到标准错误，与探测诊断互斥。默认继续输出脱敏指标。

## 工具链分区

```sh
rba pool check --manifest-path Cargo.toml --adaptive --partition-toolchain
rba pool check --manifest-path Cargo.toml --adaptive --partition-toolchain --incremental
rba status --json
```

`--partition-toolchain` 让共享池、私有快照、路由记录和输出目录使用一致的分区。分区考虑 Cargo 和 rustc 的规范路径、文件身份、详细版本、目标及增量模式。首次使用或文件变化时探测版本。Rustup 代理每次在当前目录重新解析，两者指向同一标准工具链目录时直接调用该目录下的工具。未知脚本每次探测并停用路由复用。只在可信 PATH 和可信工具链下使用。Cargo 每次实际执行，负责判定产物是否有效。

`--toolchain-key LABEL` 隐含分区开关，追加最多 64 个 ASCII 字母、数字、点、下划线或连字符。首字符不能是连字符。标签不能绕过自动识别或授权。自适应分区可用 `--incremental` 显式开启 rustc 增量编译，与已设置的环境变量冲突时拒绝执行。旧缓存仍由原有策略管理。

JSON 包含 `partition`、`compiler_route`、`decision`、`toolchain_cached`、`toolchain_us` 和 `incremental`。探测耗时已包含在 `metadata_ms` 内。`status --json` 按槽位提供分区、字节数和最近使用时间。总预算可通过 `RBA_MAX_MIB` 调整。`gc --strict --json` 预览预算回收，会跳过租用中的目录。克隆块可能重复计入。小型版本和路由记录位于构建目录外。
