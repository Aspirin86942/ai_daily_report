# 架构地图、依赖与状态所有权

## 当前产品与代码入口

本轮以 `86acc72` 为起点，按 `a0e1443` 的生产源码和 Cargo 编译目标复核。实际部署需单独读回 Windows 任务及配置。[运行记录](../current-state.md)与[性能复核](performance-20261213.md)保留当时的验收范围。[进度台账](deentropy-progress.md)跟踪源码治理和待确认事项。

用户通过 Windows 命令行或计划任务生成个人日报，在 Markdown 正文中查看事项、在独立附件中查看原文与范围。交互契约是 CLI 参数、退出码、JSON 与模板。本仓库的运行入口见 [main.rs](../../rust/daily_report/src/main.rs)，历史部署以[运行状态记录](../current-state.md)为准。

```mermaid
flowchart LR
    CLI["命令行 / Windows 任务"] --> Run["run · 每日编排"]
    Run --> Scan["scan · 当次观察与缓存"]
    Scan --> Parsers["daily_parsers · 发现、文本、Office 与 PDF 协议"]
    Scan -->|PDF 帧 v1| Worker["pdf_worker · PDFium"]
    Worker --> Parsers
    Run --> Freeze["snapshots · 冻结输入与响应"]
    Run --> Model["model · 计划、外部请求、审计"]
    Model --> Gateway["网关 · 带凭据的 Chat"]
    Model --> Magpie["本机 Magpie · 模型目录与无凭据 Chat"]
    Run --> Reports["reports · 正文、附件、来源"]
    Run --> Publish["publish · 写入与修复"]
    Run --> Store["store · 报告数据库"]
    Model --> Store
    Publish --> Store
    CLI --> Read["search / health / maintenance"]
    Read --> Store
    Read --> SearchIndex["search · 派生全文索引"]
    CLI --> Ops["operations · 自检、任务定义与运行日志"]
    Ops --> Run
    Ops --> Store
    Run --> Access["evidence · 来源权限"]
    Publish --> Access
    Access --> Config["config · 初始及当前配置"]
    Freeze --> Quota["processing_cache · 配额与锁"]
```

箭头表示主要调用或协议依赖。上图省略了同一进程内的工具函数。三个 Cargo 包之间只有两个产品包依赖共享解析库。扫描器启动配套 PDF 子进程，两者通过有版本号的消息通信。[Cargo 工作区](../../rust/Cargo.toml) · [PDF 协议](../../rust/daily_parsers/src/pdf_wire.rs)

| 范围 | 规则与状态所有者 | 可核对的边界 |
| --- | --- | --- |
| 输入、配置与身份 | `cli` 解析参数，`config` 合并默认值、指定配置和环境变量。`AppConfig::personal_scan` 判定个人模式，`Recovery` 定义个人工作时限、收尾时限和报告锁等待，`scan::config` 生成解析配置 | 配置与恢复指纹由固定样本验证。程序和解析器分别定义身份输入，共用文件校验与哈希规则。解析器变更需配套构建工作进程 |
| 扫描与解析 | `scan::scheduler` 管理每轮派发预算，`scan::snapshot` 决定回放或重扫，`scan::allocation` 分配摘录，`scan::reason` 定义跨模块的原始缺口原因。`daily_parsers` 定义各格式的提取、范围和持久标签。`pdf_worker` 管理 PDFium | `PdfPageAudit` 核对计划内的页码和首个文字页。协议和缓存分别验证中断与完整性。61 个持久标签按历史样本双向验证 |
| 权限与外部服务 | `evidence` 判定材料使用范围，`run` 在发送前和生成报告时复核，`publish` 在待发布的详版报告首次写出时再次核验。`config::ModelRoute` 区分本机与网关，`Llm::verified_token_limits` 提供容量信息，`model::plan` 计算请求预算，`model::transport` 执行网络请求，`model::response` 分类响应，仅使用本地固定文案和 HTTP 状态生成外部错误摘要 | 配置状态、任务计划和请求准入共用容量定义。预览、已发请求、结果未知和权限变化均有独立测试 |
| 运行与恢复 | `run::personal` 负责编排，`PersonalInput::report_for_run` 按冻结输入 v5、v6、v7 组装结果。`model::personal::step` 选择历史提示词和精简规则，`model::runner` 执行计划。`store` 持久化运行阶段与调用，`snapshots` 拥有快照文件名 | 恢复使用保存的输入和调用台账。已落库待发布的运行优先恢复，历史提示词、正文和附件均有字节校验 |
| 表现与检索 | `reports` 验证内容，使用 `active_template!` 嵌入模板，负责正文试排、渲染与附件标注。`publish` 协调附件和正文，`search::refresh` 编排同步与重建，`search::storage` 维护索引结构和读写。存储和附件提取均用 `search::types` 核对来源范围 | `reports` 不依赖 `scan`，`publish` 不依赖 `processing_cache`。历史模板与提示词按版本回放，搜索消费发布的文本与范围 |
| 数据与并发 | `store` 拥有报告库，`store::queries` 拥有恢复、健康和回滚共用的待处理条件。`scan::cache` 拥有扫描索引，`processing_cache` 拥有临时配额账本、快照目录与处理锁 | 数据库事务、报告字节锁、健康文件独占锁和不可变文件各有自己的生存期。[状态载体与路径](#当前状态所有权) |
| 错误、日志与运维 | `ReportError::as_json` 统一 CLI 和日志中的错误字段，`ReportError` 给出整次运行的重试建议，`model` 管理步骤内重试，`health` 汇总诊断，`operations` 生成任务定义和日志，`main` 返回退出码 0、1、2 或 3 | PowerShell 比对 Windows 任务的动作与各个触发器，调度替身验证与计划不符的情形 |
| 测试、构建与历史工具 | Cargo 声明产品入口与依赖。PowerShell 脚本负责打包、校验与任务运维。Python 工具负责构建身份、合成材料和历史文件维护 | 架构检查读取实际编译目标与源码，覆盖条件模块路径、解析身份排除与直接嵌入资源。历史压缩的清单扫描、回退预检及实际处理共用批次计数。去重按组检查 |

模板拥有日报的可见版式。仓库中的 `.archify` 保存有日期的架构图，`outputs` 和受版本管理的 `.artifacts` 保存历史资料。当前产品、离线验收工具及历史资料按各自入口核对。[任务池](deentropy-progress.md)记录已核实的重复与治理结果，[决策记录](deentropy-adr.md)说明兼容边界与待确认事项。

### 2026-12-13　正式版的性能与恢复检查

以下职责已在 `rust-20261213-performance-02` 生效。[实测记录](deentropy-progress.md)区分完整命令耗时、局部算法和功能回归。

| 入口 | 当前职责 | 可验证的约束 |
| --- | --- | --- |
| `discovery::ArchivedPathFilter`、`evidence::EvidencePermissions` | 仅合并相同的权限规则。选材及模型准备、发送、返回和发布各阶段按当时的目录状态核对每个不同来源 | 移走目录、目录联接变化、原后缀与识别格式不同、发送或发布前撤权 |
| `scan::scheduler`、`scan::source_guard` | 按剩余名额并发核对身份，首次、缓存和快照共用预算规则，正文读取失败时不复用 | 预留页数、派发状态、跨进程配对、失效快照重新扫描、字节范围锁 |
| `office::xlsx::xml`、`office::spreadsheet` | 按工作簿关系定位原表，按分段表头和单位识别数字。同级数据在不同工作表间轮选 | 异常、合计、单位、共享文字、重复坐标、读取上限以及未覆盖范围 |
| `model::personal`、`reports::personal` | 保留完整事项和下一步，用冻结的附件链接校验排版 | 按整块选择，精简失败时复核最终全文。同次冻结复用字段编码，旧计划、提示词与附件可逐字节回放 |
| `run::personal::LogContext`、`publish` | 用实际运行编号记录恢复结果，只有磁盘上唯一匹配的候选可以自动完成版本切换 | `model_calls` 保留原字段含义，调度成功时 `new_model_calls` 单列新增登记。已有附件被修改时保留用户内容 |
| `store::queries`、`store::personal`、`personal_recovery` | 核对当日指针与历史执行时间。压缩使用单连接临时表，事务内复核主库版本 | 不增加正式表。已发布版本、可恢复输入、历史诊断和永久计数各有保留规则 |
| `search::revision`、`search::storage` | 先核对源文件与派生索引身份，再判断复用、同步或重建 | 并发读者、无关数据库保护、新旧版本交替查询、来源筛选、超大日报和不完整索引 |
| `processing_cache::CacheQuota`、`snapshots::SnapshotStore` | 对账、预留、安装和提交按同一份文件身份与峰值计量 | 首次锁文件、临界容量、交错写入、中断保存和历史响应复用 |

### 现役技术方案

| 范围 | 选用技术 | 权威定义 |
| --- | --- | --- |
| 命令与显示 | `clap` 解析命令，`serde` 处理数据格式，`MiniJinja` 渲染模板 | `cli`、`reports` 和 `templates/` |
| 配置与时间 | `serde-saphyr` 读取 YAML，`chrono` 处理上海日期和 UTC 窗口 | `config`、`types` 和 `scan::config` |
| 解析与并发 | `rayon` 调度并行工作，文本和 Office 在主进程内解析，PDFium 在独立进程中运行 | [按格式列出的解析器与执行通道](../scanner-backends.md)、`rust/daily_parsers/src/pdf_wire.rs` |
| 状态与检索 | `rusqlite` 管理 SQLite 事务，FTS5 提供全文索引，SHA-256 核对文件和冻结内容 | `store`、`search`、`scan::cache`、`snapshots` 与 `infra::json` |
| 模型通信 | `url` 解析地址，`reqwest` 执行请求。传输层统一限制读取量。业务层决定重试、复用和记账 | `config`、`model::transport`、`model::response`、`model::runner`、`store::calls` |
| 构建与运行 | Cargo 配套编译，PowerShell 打包和管理 Windows 任务，Python 用于离线验收与历史维护 | [工作区清单](../../rust/Cargo.toml)、[构建输入](../../rust/build-inputs.json)和[持续集成检查](../../.github/workflows/rust-gates.yml) |

### 按业务变化分配工作

工作区有三个 Rust 包，命令行和计划任务共用日报程序。界面包括命令帮助、终端输出、JSON 和 Markdown 模板。没有独立的网页或桌面组件库。下表的路径相对 `rust/daily_report/src`，跨包路径从仓库根目录起算。右列给出可独立验证的测试入口。

| 修改目标 | 主要写入范围与交互契约 | 直接验证 |
| --- | --- | --- |
| 命令、显示与模板 | `cli.rs` 与 `main.rs` 负责参数、错误输出和退出码。`reports` 负责报告格式，`templates/` 负责版式。现役模板清单与历史模板字节独立校验 | `cli_runtime`、`templates`、`v2_frozen_replay` |
| 日报与恢复 | [run/personal/mod.rs](../../rust/daily_report/src/run/personal/mod.rs) 中的 `run_report` 和 `run_daily` 指向同一函数。`run/personal/input.rs` 识别冻结版本、核对入选材料。历史输入 v5、v6、v7 的配对见 [ADR-045](deentropy-adr.md) | `personal_scan`、`personal_pipeline`、`state_recovery` |
| 外部模型与权限 | `model/plan.rs` 维护计划版本和容量。`model/runner.rs` 复用校验过的字节，`run/personal/transport.rs` 只接收匹配的材料。`evidence.rs` 复核访问权限，`store/calls.rs` 保存调用状态 | `personal_scan`、`detailed_personal_model`、`personal_model`、`maintenance` |
| 配置与凭据 | `config/load.rs` 处理来源及覆盖顺序，`config/schema.rs` 定义类型，`config/validate.rs` 校验设置、恢复指纹及模型路由。仅网关分支可携带密钥与代理。本机目录原生接口由配置推导，`model/transport.rs` 负责 HTTP 与响应限额 | `config_defaults`、`cli_config`、`operations`、`model::transport::tests` |
| 文件发现与解析 | `rust/daily_parsers` 定义格式、页审计、执行通道和 PDF 帧。`rust/pdf_worker` 管理文档句柄。`scan/parse.rs` 汇总原后缀与实际 Office 格式的准入规则，执行、缓存和来源授权共用该规则 | `discovery`、`office`、`pdf_stdio`、`scan::tests`、`personal_scan` |
| 调度、缓存与快照 | `scan/scheduler.rs` 负责当次预算。`scan/cache` 校验记录和引用，`scan/snapshot.rs` 复核顺序与预算。缓存记录可重建，已冻结的报告输入按原始字节恢复 | `scan::cache::tests`、`personal_cache` |
| 报告库与发布 | `store` 在事务内持有运行、调用和正式版本指针。`publish.rs` 负责附件先行、正文替换、冲突保护和修复 | `publication`、`personal_retirement`、`v2_app_boundaries` |
| 检索与维护 | `store/core.rs` 定义报告库的检索触发器。`search/storage.rs` 管理独立索引及重建视图。`maintenance` 保护跨代引用 | `search`、`maintenance`、`state_recovery` |
| 时间、文件与锁 | `types.rs` 定义时区与文件名，`infra` 负责路径、哈希、SQLite 打开策略和首字节报告锁。`health.rs` 保留与 PowerShell 互斥的健康文件锁 | `infra::locking`、`health`、`health_persistence` |
| 错误、重试和可观测性 | `ReportError` 保留错误码，`model/runner.rs` 区分通信失败、输出错误和已有响应，`operations` 与 `health` 分开记录调度、健康和通知结果 | `scheduled_log`、`cli_runtime`、`windows_health_notify.ps1` |
| Windows 任务与回滚 | `operations/task_plan.rs` 生成计划，`scripts/daily_task_common.ps1` 解析一次读回，`scripts/kernel_task_rollback.ps1` 在两个时点独立核验 | `windows_operations.ps1`、`windows_daily_scan.ps1`、`personal_operations.ps1`、`windows_kernel_rollback.ps1` |
| 构建和离线工具 | `rust/build-inputs.json` 定义受支持的目标与固定输入，`scripts/build_windows_release.ps1` 构建配套程序。Python 负责合成验收、构建身份和历史维护测试 | `architecture_contracts`、`bundle_acceptance`、`windows_release.ps1`、`tests/test_*.py` |

并行开发时按表中的状态归属划分写入范围。涉及共享格式时，先约定字段、合法状态及兼容样本，由一处提交定义，生产者和消费者分别验证。修改解析器身份输入后，使用同一条 Cargo 命令构建主程序和 PDF 工作进程，再执行依赖进程握手的测试。每个工作树使用独立的构建目录、合成配置、数据库与输出目录。

### 当前状态所有权

| 状态载体 | 写入归属 | 恢复或核对入口 |
| --- | --- | --- |
| `reports.sqlite3` 中的运行、调用、报告和附件字节 | `store::core::write_transaction` 管理运行、调用与发布等业务写入的提交，`store::queries` 定义待处理条件 | `run::personal` 续跑，`publish` 恢复输出，`health` 通过只读事务核对 |
| `scan_cache_v4.sqlite3` 中的解析结果、负缓存和扫描快照 | `scan::cache` 校验身份、窗口及页观察，`ScanCache::write_transaction` 统一写入或清理、容量淘汰与提交后检查点 | `scan` 按解析器及配置身份查询。同库可保留新旧记录，健康检查验证索引结构 |
| `report_search.sqlite3` 派生检索索引 | `search::refresh` 从已保存的报告重建或增量同步，`search::storage` 中的 `IndexUpdate` 管理版本与完整性，`ReportRegistry` 管理报告登记和片段 | v7 的 `context_ranges_revision` 记录范围核验进度，旧写入方修改片段时由触发器清除。报告正文以业务库为准 |
| `daily_cache` 配额与不可变输入 | `processing_cache` 负责处理锁、数据及台账空间和保留期。`snapshots::SnapshotStore` 核对不可变内容，按每个模型步骤的实际请求和计划计算写入峰值 | `model::runner` 先复用已验证的响应，再按需申请新调用。个人续跑按保存的引用读取。历史 `run_snapshots` 使用原目录规则 |
| 已发布的 Markdown 正文和附件 | `publish` 先安装不可变附件，再发布正文 | `repair-output` 从业务库恢复，外部修改的文件受冲突检查保护 |
| 健康结果与调度日志 | `health` 写健康文件，PowerShell 加入任务读回，两者共用健康发布锁。`operations` 写调度事件 | `health_notify.ps1` 读取指定 UTF-8 文件，执行失败与通知失败单独记录 |
| 历史归档与旧程序包 | 保留的版本拥有对应格式、工作进程和维护入口 | 查询与恢复按历史契约执行，临时扫描缓存的保留规则独立 |

### 复核规则归属

`single_source_of_truth_invariants` 按业务领域分为 14 项检查。`a0e1443` 导出 106 条具名规则，涉及 50 个生产文件。各组共用一次生产语法树解析，失败时标明断言位置和越界文件。下列 PowerShell 命令导出实际命中的生产文件，路径相对 `rust/`。使用原来的名称作为过滤前缀可运行全部分组，精确运行单组时使用完整测试名。

```powershell
$previousEncoding = [Console]::OutputEncoding
try {
    [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
    $records = cargo test --manifest-path rust/Cargo.toml -p ai-daily-report --locked --test architecture_contracts single_source_of_truth_invariants -- --show-output
} finally {
    [Console]::OutputEncoding = $previousEncoding
}
if ($LASTEXITCODE -ne 0) { $records; throw 'Rule ownership check failed' }
$owners = [string[]]@($records | Where-Object { $_.StartsWith('owner ') } | ForEach-Object { $_.Substring(6) })
if (!$owners.Count) { throw 'No ownership records' }
[Array]::Sort($owners, [StringComparer]::Ordinal)
[IO.File]::WriteAllLines((Join-Path $PWD 'rule-owners.jsonl'), $owners, [Text.UTF8Encoding]::new($false))
```

只复核快照引用和种类时，可运行以下命令。

```powershell
cargo test --manifest-path rust/Cargo.toml -p ai-daily-report --locked --test architecture_contracts single_source_of_truth_invariants::snapshot_references_and_kinds -- --exact
```

导出的 `rule` 是规则或持久化标签，`files` 是当前命中的文件。每条规则在[归属测试](../../rust/daily_report/tests/architecture_contracts/single_source_of_truth_invariants.rs)中定义匹配条件和允许范围。扫描与报告各自保留两个同名原因值，PDF 限额涉及协议和请求构造，SQLite 打开方式区分共享连接与扫描缓存。对于这些有多处命中的规则，应按业务语义复核。检查覆盖明确的标记、字段访问、调用和静态 SQL，无法证明运行时拼接的 SQL、任意宏展开和全部类型推导的归属。

106 条规则中有 12 条通过 [Cargo 依赖和源码路径检查](../../rust/daily_report/tests/architecture_contracts.rs)约束外部库的使用范围。检查按产品清单解析普通依赖名和改名，排除开发、构建与纯测试引用。它只能识别显式路径，无法追踪任意内部重导出。模型模块经报告模块访问模板引擎的路径另有依赖图检查。

### 如何复核当前依赖图

下表按同一口径对照 2026-12-26 的起点 `86acc72` 与验收代码 `a0e1443`。四个入口在两次检查中均无环。每对节点只计一次，跨目标引用按调用方顶层模块汇总。每条边保留一个引用位置。明细可用本节命令重新导出，避免在源码中保存会随行号变化的图副本。

| 编译入口 | 节点 | 目标内直接依赖 | 跨目标显式引用 |
| --- | ---: | ---: | ---: |
| `daily_parsers/src/lib.rs` | 41 → 41 | 118 → 126 | 0 → 0 |
| `daily_report/src/lib.rs` | 95 → 93 | 491 → 503 | 27 → 28 |
| `daily_report/src/main.rs` | 9 → 8 | 13 → 10 | 13 → 13 |
| `pdf_worker/src/main.rs` | 13 → 13 | 23 → 23 | 14 → 15 |
| **合计** | **158 → 155** | **645 → 662** | **54 → 56** |

目标内新增 40 条边，移除 23 条。按顶层模块归并后，唯一新增的依赖方向是 `personal_recovery → reports`，用于复核省略类别。跨目标新增两条，分别用于报告复用解析状态标签、OCR 资源复用 PDF 文件校验的打开策略。56 条跨目标引用包括同包程序引用自身库的 11 条和跨包的 45 条。

新增节点为 `model::response`、`reports::personal::types::omission` 和 `scan::reason`。移除独立的 Magpie 传输子模块、CLI 的错误 JSON 构造函数及四个库根通信错误常量节点。错误码仍由 `ReportError` 维护。图中的根定义单独计数，节点数量与源文件数含义不同。

#### 历史对照

2026-12-13 按编译目标统计的结果如下。每对调用方与被引用节点只计一次，导出文件保留引用位置。跨目标引用包含同包程序引用自身库的 11 条和跨包的 43 条。

| 编译入口 | 子模块和根定义节点 | 目标内直接依赖 | 跨目标显式引用 | 循环 |
| --- | ---: | ---: | ---: | ---: |
| `daily_parsers/src/lib.rs` | 40 | 114 | 0 | 0 |
| `daily_report/src/lib.rs` | 94 | 488 | 27 | 0 |
| `daily_report/src/main.rs` | 9 | 13 | 13 | 0 |
| `pdf_worker/src/main.rs` | 13 | 23 | 14 | 0 |
| **合计** | **156** | **638** | **54** | **0** |

与 `321ea94c` 逐边核对，节点不变，目标内新增 10 条、移除 1 条。调度器直接核对来源身份，日报恢复和扫描缓存复用文件操作，业务库与检索模块复用编码、事务及读取规则。跨包新增两处引用，分别是处理缓存核验文件哈希、检索核验数据库文件身份。生产 Rust 源码共 134 个文件、34,351 行。33 个模块的全部计量值与已审查的基线相符。

#### 检查与导出命令

架构检查通过离线 `cargo metadata` 取得工作区产品目标及其库或可执行程序类型，并与批准入口逐项比较。新建 `src/bin/*.rs` 或通过清单指定其他入口，会在测试中显示具体路径。自定义文件名的可执行入口同样按入口层检查。新增模块直接在已有产品入口的语法树中发现。

在仓库根目录运行下面的命令。每行从调用方指向被引用的顶层模块、根定义或显式引用的工作区库。四个编译入口的完整子模块图均使用 Tarjan 算法检查循环。其他检查覆盖跨包规则的唯一来源、活动模板与发布清单、构建依赖版本、示例配置及脚本编码。根文件中的 `ReportError`、`reader_sha256`、`valid_sha256` 等共享定义单列。没有依赖时，箭头右侧为空。

`workspace_module_complexity` 按编译入口与顶层模块输出生产语句数、分支数和最深嵌套。任一指标偏离[模块基线](../../rust/daily_report/tests/architecture_contracts/complexity.json)会列出模块名、原值、现值与增量。增量按模块独立复审，计量范围与基线更新规则见[决策记录 ADR-055](deentropy-adr.md#adr-055按编译入口和顶层模块审查复杂度增量)。

```powershell
cargo test --manifest-path rust/Cargo.toml -p ai-daily-report --locked --test architecture_contracts -- --show-output
```

查看当前嵌套最深的位置，可以单独运行下面的命令。每条 `nesting` 记录依次给出深度、所属模块和相对于 `rust/` 的文件与行号。指标通过时输出所有并列位置。基线不匹配时只补充变化模块的位置，行号不写入基线。位置用于定位，不能替代业务复杂性和错误路径的复审。

```powershell
$measurements = cargo test --manifest-path rust/Cargo.toml -p ai-daily-report --locked --test architecture_contracts workspace_module_complexity -- --exact --show-output
$measurements | Select-String '^nesting '
if ($LASTEXITCODE -ne 0) { $measurements; throw 'Module complexity changed' }
```

完整依赖图可导出为每行一条 JSON 记录。每条记录对应一个 Cargo 产品目标。`module_dependencies` 列出当前编译目标中各节点的直接依赖，包括没有出边的节点。`workspace_imports_by_top_level` 按调用方顶层模块列出对工作区库目标的显式引用。边值是相对于该编译入口目录的源文件和行号。下面的 PowerShell 命令可在任一工作树重新生成当前图。

```powershell
$records = cargo test --manifest-path rust/Cargo.toml -p ai-daily-report --locked --test architecture_contracts workspace_has_zero_submodule_cycles -- --exact --show-output
if ($LASTEXITCODE -ne 0) { throw 'Architecture check failed' }
$graph = [string[]]($records | Where-Object { $_.StartsWith('{') })
[IO.File]::WriteAllLines((Join-Path $PWD 'module-dependencies.jsonl'), $graph, [Text.UTF8Encoding]::new($false))
```

| 日报程序层级 | 模块 | 边界 |
| --- | --- | --- |
| 5　入口 | `main`、`cli`、库根 | 参数解析、格式选择、退出码（`0/1/2/3`）和运行装配 |
| 4　用例 | `run`、`operations`、`health`、`maintenance`、`search`、`personal_recovery` | 生成、巡检、保留、检索和恢复；搜索与保留逻辑只消费所需输入 |
| 3　服务 | `model`、`publish`、`store` | 远程调用、文件发布、业务库和事务；`publish` 禁止依赖 `processing_cache` |
| 2　领域 | `config`、`evidence`、`reports` | 有效配置与指纹、材料权限、报告结构和显示规则；`reports` 禁止依赖 `scan` |
| 1　处理与存储 | `processing_cache`、`scan`、`snapshots` | 本次扫描、临时配额和不可变输入；`snapshots` 仅允许依赖 `{infra, processing_cache, types, ReportError}` |
| 0　基础 | `types`、`infra` | 共享标识、时间边界、规范化字节、文件和锁 |

`daily_parsers` 的格式解析与 PDF 协议可以使用共享契约，契约可以使用设置与发现类型。`pdf_worker` 入口调度读取器，读取器使用错误、文件来源、原文摘录和按功能编译的识字模块。Cargo 清单约束包之间的方向，架构测试同时检查各包的顶层分层方向、全工作区子模块零环约束以及基础模块的窄依赖白名单。

三轮治理验收（2026-12-05，分支 `Aspirin86942/arch-deentropy-20261205`）的四个编译入口实测如下。边按调用方与目标去重，根文件本身不计入顶层模块数，全部 156 个子模块及根定义节点均为 **0 环**，生产源码 **31,780 行 / 134 个文件**（上限 **31,800 行**）。

| 编译入口 | 顶层模块 | 单列根定义 | 子模块及根定义节点（0 环） | 编译目标内顶层依赖边 | 对工作区库目标的显式引用 |
| --- | ---: | ---: | ---: | ---: | ---: |
| `daily_parsers/src/lib.rs` | 6 | 5 | 40 | 13 | 0 |
| `daily_report/src/lib.rs` | 18 | 5 | 94 | 103 | 24 |
| `daily_report/src/main.rs` | 0 | 8 | 9 | 13 | 13 |
| `pdf_worker/src/main.rs` | 5 | 4 | 13 | 15 | 14 |
| **合计** | **29** | **22** | **156** | **144** | **51** |

## 历史基线 `b69a04a4`

本文档记录项目在架构重构工作树（分支 `refactor/arch-deentropy-20261129`，基线提交 `b69a04a4`）下的完整架构测绘。

## 1. 工作区结构与模块规模基线

工作区包含三个 Rust Crate（[Cargo.toml](../../rust/Cargo.toml)）：

| Crate | 职责边界 | 顶层模块数（含 `_root_`） | 非测试行 | 内联测试行 | 模块环（SCC） |
| --- | --- | ---: | ---: | ---: | ---: |
| `daily_report` | CLI、每日流程、扫描调度与缓存、报告存储与发布、检索、健康检查与运维 | 18 | 19,810 | 2,463 | 1（12 个模块互相成环） |
| `daily_parsers` | 文件发现、文本与 Office 进程内解析、共享证据契约、PDF 通信帧 | 7 | 9,415 | 1,205 | 1（`contract <-> settings`） |
| `pdf_worker` | 隔离 PDFium 解析与可选 OCR 子进程 | 5 | 1,506 | 124 | 0（已无环） |
| **合计** | — | **30** | **30,731** | **3,792** | **2** |

## 2. 基线模块依赖图与强连通分量（SCC）

### 2.1 `daily_parsers`（1 个环：`contract <-> settings`）
- `settings -> contract`：`settings/mod.rs:7` 仅重导出 `crate::contract::SourceGuardKind`。
- `contract -> settings`：`contract/mod.rs:2-8` 使用 `settings::Validate`、`require_range`、`require_source_version`、`require_absolute_path`、`OfficeParseProfile` 与 `PdfPageAudit` 等设置校验原语。
- 其余模块（`discovery`、`text`、`office`、`pdf_wire`）均为有向无环依赖。

### 2.2 `daily_report`（1 个 12 模块巨环）
基线非测试代码的 12 模块强连通分量：
`{config, evidence, maintenance, model, processing_cache, publish, reports, run, scan, snapshots, store, types}`。

关键反向/跨层依赖边（实体测绘自 `src/**/*.rs`）：
1. `types -> snapshots`：`new_run_id` / `RunContext::validate` 直接调用 `crate::snapshots::{digest, valid_run_id}`。
2. `snapshots <-> processing_cache`：`snapshots.rs` 依赖 `processing_cache::{write_immutable, write_reservation_bytes, CacheQuota, CacheReservation}`；`processing_cache.rs` 反向依赖 `snapshots::reject_redirects` 与 `config::AppConfig`、`store::locking::ReportLock`、`maintenance::write_synced`。
3. `store -> {processing_cache, reports, snapshots}`：`store/locking.rs` 调用 `processing_cache::normalized` 与 `snapshots::{digest, reject_redirects}`；`store/reports.rs` / `store/periods.rs` 反向解析 `reports::personal::PersonalReport` 与 `reports::period`。
4. `config -> {reports, scan, snapshots}`：`config.rs` 反向导入 `reports::personal::MAX_FILE_CHARS` 与 `scan::cache::CACHE_FILENAME`。
5. `reports <-> evidence`：`reports/personal.rs` 导入 `evidence::EvidenceRef`，而 `evidence.rs` 导入 `reports::data::ReportSource` 与 `config::AppConfig`、`scan::config::normalize_scanner_settings`。
6. `reports <-> model`：`reports/period.rs:1` 仅为了 `invalid()` 错误构造而导入 `model::contracts::invalid`；同时 `model/personal.rs` 消费 `reports::personal::*`。
7. `scan -> {snapshots, store, types}`：`scan/cache.rs` 引用 `store::locking::ReportLock` 与 `snapshots::valid_hash`；`scan/cache/records.rs` 引用 `snapshots::digest`；`scan/cache/storage.rs` 引用 `snapshots::reject_redirects`。
8. `maintenance -> {run, snapshots, store, types}`：`maintenance/retention.rs` 反向依赖上层编排 `run::App`。

### 2.3 目标 6 层无环有向图（DAG）

```
Layer 5 (Entry):      cli, main
Layer 4 (Use-Cases):  run, operations, health, maintenance, search, personal_recovery
Layer 3 (Services):   store, model, publish
Layer 2 (Domain):     config, reports, evidence
Layer 1 (Core/IO):    snapshots, scan, processing_cache
Layer 0 (Leaf/SSOT):  types, infra (fs, json, locking, sqlite)
```

- `daily_parsers` 目标：`office`, `text`, `pdf_wire` -> `contract` -> `settings`, `discovery`（strict DAG，0 环）。
- `pdf_worker` 保持无环：`main` -> `reader` -> `excerpt`, `ocr`, `source`。

## 3. 状态与持久化所有权地图

| 持久化载体 / 锁 | 文件/路径标识 | 规范所有者（目标） | 基线越权访问点 |
| --- | --- | --- | --- |
| 报告主库（Schema v1） | `data/db/reports.sqlite3` | `store`（含 `store::queries` 只读查询层） | `health.rs`、`operations.rs`、`personal_recovery.rs`、`maintenance/retention.rs`、`operations/rollback.rs` 直接拼接 SQL 与元数据键 |
| 个人扫描缓存 | `data/db/scan_cache_v4.sqlite3` | `scan::cache` | `config.rs`、`health.rs` 硬编码文件名或直接建连 |
| 全文检索索引 | `data/db/report_search.sqlite3` | `search` | 归属基本清晰（`search.rs` 从 `reports.sqlite3` 只读同步） |
| 个人处理配额与保留 | `data/daily_cache/.cache-ledger.json` | `processing_cache` | `health.rs`、`operations.rs`、`operations/rollback.rs` 直接拼路径或自行遍历目录统计字节 |
| 运行不可变快照 | `data/run_snapshots/` + `daily_cache/snapshots/` | `snapshots` + `processing_cache` | `run.rs` 硬编码 `"run_snapshots"`，`maintenance/retention.rs` 反向依赖 `run::App` 并直接删除快照 |
| 报告/处理 OS 字节锁 | `.report-<hash>.lock` | `infra::locking::ReportLock` | 原错置于 `store::locking`，导致 `processing_cache` 与 `scan::cache` 反向依赖 `store` |
| 健康发布文件锁 | `logs/.health-publish.lock` | `health`（与 `scripts/health_notify.ps1` `FileShare.None` 配对） | 无（必须保持 `File::try_lock()` 语义，禁止改为字节-0 `LockFileEx`） |

## 4. 重复实现与规范偏离清单

| 类别 | 重复/偏离位置 | 规范收口目标 |
| --- | --- | --- |
| 路径 `\\?\` 前缀剥离 | `operations.rs::display_path`、`processing_cache.rs::normalized`、`evidence.rs::comparable` | 收口至 `infra::fs::{strip_verbatim_prefix, display_path, normalized_path}` |
| 原子落盘 / 有界读取 / 文件哈希 | `maintenance/files.rs`（30 行浅模块）、`health.rs::write_report`、`store/maintenance.rs::file_sha`、`publish.rs::output_hash` | 收口至 `infra::fs::{write_synced, read_bounded_bytes, write_atomic, file_sha256, optional_file_sha256}` 并删除 `maintenance/files.rs` |
| 64 位小写十六进制校验 | `snapshots.rs::valid_hash` vs `reports/data.rs::sha256`（重复实现） | 统一使用 `infra::json::valid_hash` |
| 上海时区偏移量 `UTC+8` | `types.rs::shanghai()` vs `reports.rs:75` 直接 `FixedOffset::east_opt(8 * 3600)` | 全仓统一调用 `types::shanghai()`，以架构测试守卫 |
| 领域常量与文件名魔法字符串 | `"personal_work"`、`"Asia/Shanghai"`、`180_000`、`2_000`、`"reports.sqlite3"` 等散布 5–9 个文件；`personal_run:`/`personal_calls:`/`personal_summary:` 散布 5 个文件 | 系统级常量与文件名收口至 `types.rs` + `AppConfig` 路径访问器；元数据键前缀收口至 `store` |
| 只读 SQLite 打开与一致性检查 | `health.rs`、`operations.rs`（缺少 `busy_timeout`）、`operations/rollback.rs`、`search.rs` | 收口至 `infra::sqlite::{open_read_only, open_read_only_nolock, quick_check, quick_check_yielding}` |
| 浅层转发 / 单文件畸轻模块 | `model/contracts.rs`（5 行，引入双向环）、`maintenance/files.rs`（30 行） | 分别内联至 `model/mod.rs`（局部 `reports/period.rs` 错误辅助）与 `infra/fs.rs` 并删除 |
| 职责过载与超长函数 | `operations.rs`（477 行混合 4 类职责）、`config.rs`（753 行）、`model/mod.rs::execute_frozen`（166 行）、`maintenance/retention.rs::cleanup`（241 行）、`health.rs::check`（175 行）、`health.rs:350/366` 重复有效摘要 SQL 谓词 | 按职责内聚拆分模块与私有阶段函数；统一 `store::queries` 单一 SQL 谓词 |
| `PARSER_CONTENT_IDENTITY` 覆盖 | `rust/parser-inputs.json` 列举了 `config.rs`、`run.rs`、`run/personal_scan.rs`、`scan`；若提取 `infra` 或拆分 `config/` 须同步核对并保持 `test_parser_content_identity.py` 全绿 | 拆分 `config/` 时同步更新 `rust/parser-inputs.json`（保留 `publish.rs` 独立于解析构建身份之外） |
