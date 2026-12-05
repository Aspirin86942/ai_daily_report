# 架构地图、依赖与状态所有权

## 当前产品与代码入口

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
    Run --> Reports["reports · 正文、附件、来源"]
    Run --> Publish["publish · 写入与修复"]
    Run --> Store["store · 报告数据库"]
    Model --> Store
    Publish --> Store
    CLI --> Read["search / health / maintenance"]
    Read --> Store
```

箭头表示主要调用或协议依赖。上图省略了同一进程内的工具函数。三个 Cargo 包之间只有两个产品包依赖共享解析库。扫描器启动配套 PDF 子进程，两者通过有版本号的消息通信。[Cargo 工作区](../../rust/Cargo.toml) · [PDF 协议](../../rust/daily_parsers/src/pdf_wire.rs)

| 范围 | 规则与状态所有者 | 可核对的边界 |
| --- | --- | --- |
| 输入、配置与身份 | `cli` 解析参数，`config`（含 `config/schema.rs`、`load.rs`、`validate.rs`）合并默认值、指定配置和环境变量，`scan::config` 生成解析配置 | 配置指纹保护恢复；模板、引擎、解析器各有构建身份，且 `example_config_loads_and_validates` 与 `build_inputs_matches_cargo_manifests` 门禁持续守卫 |
| 扫描与解析 | `scan` 调度、分配摘录、记录遗漏与写缓存，`daily_parsers` 实现格式解析并定义证据（`AuditTextBuilder`、`ErrorCode`/`ParserBackend`、`discovery/{filter,file_identity}`），`pdf_worker` 管理 PDFium | 单文件解析字符、全部文件字符、输入字节、处理时限分别计量；三包共享跨包 verbatim 前缀剥离与 64 位小写 SHA-256 校验 |
| 权限与外部服务 | `evidence` 判定材料可用范围，`run` 在发送与发布前复核，`model::transport` 执行网络请求（复用 `config::valid_endpoint_url` 与 4 项可重试错误码常量） | 检查失败、预览、已发请求和响应未知均有独立测试 |
| 运行与恢复 | `run::personal/{mod,input,legacy,transport}` 按 `LegacyV5`/`DetailedV6`/`BoundedV7` 显式编排，`model/{plan,runner}` 与 `model/personal/{planner,step,validation}` 无环协作，`store` 持久化运行阶段与调用，`snapshots` 统一快照文件名语法 | 已冻结材料选材后提交最终输入；修复从保存的输入或报告恢复，`snapshots` 仅依赖 `{infra, processing_cache, types, ReportError}` |
| 表现与检索 | `reports` 验证报告内容并渲染模板（`active_template!` 单点嵌入活动模板），`publish` 协调附件和正文，`search/{types,extract,render,attachment}` 建立可重建索引 | `reports` 不依赖 `scan`，`publish` 不依赖 `processing_cache`；历史模板与提示词按版本回放，搜索消费发布的文本与范围 |
| 数据与并发 | `store`（`store/core.rs` + `queries.rs` + `personal.rs`）拥有报告库，`scan::cache`（含 `check_existing`）拥有扫描索引，`processing_cache` 封装 `.cache-ledger.json`、快照子目录与锁，`infra` 提供 `ReportLock`、`write_immutable_file` 与只读/读写防重定向 SQLite 入口 | SQLite 事务、OS 字节锁（原 `store/locking.rs` 已删除）、独立的 `logs/.health-publish.lock`（`File::try_lock()`）与不可变文件各有不同生命周期 |
| 错误、日志与运维 | `ReportError` 保留对外错误码，`model` 管理调用重试，`health` 汇总诊断，`operations` 生成计划与日志，`main.rs` 保留退出码 `0/1/2/3` | PowerShell 读取既有任务和健康文件，调度替身用于验证；模型凭据只由配置与传输路径消费 |
| 测试、构建与历史工具 | Cargo 管理两个程序和共享库，PowerShell（`scripts/release_common.ps1` 等 14 份纯 ASCII 无 BOM 脚本）打包与校验，Python（`scripts/_historical_artifact_common.py` 等标准库工具）验证身份、维护与恢复，Rust 集成测试共用 `tests/support/http_stub.rs` | 固定的 PDFium、协议配对、本地 HTTP 替身、历史字节夹具和数据库状态测试 |

模板拥有日报的可见版式。仓库中的 `.archify` 保存有日期的架构图，`outputs` 和受版本管理的 `.artifacts` 保存历史资料。当前产品、离线验收工具及历史资料按各自入口核对。[任务池](deentropy-progress.md)记录已核实的重复与治理结果，[决策记录](deentropy-adr.md)说明兼容边界与待确认事项。

### 如何复核当前依赖图

在仓库根目录运行下面的命令。每行从调用方指向被引用的顶层模块、根定义或显式引用的工作区库；同时对全部四个编译入口的完整子模块图运行 Tarjan 强连通分量检查，并校验跨包单一真相来源、活动模板与发布清单一致性、`build-inputs.json` 与 `Cargo.toml` 版本同步、示例配置校验、14 份 PowerShell 脚本纯 ASCII 无 BOM 以及生产源码行数上限（`31,800` 行）。根文件中的 `ReportError`、`reader_sha256`、`valid_sha256` 等共享定义单列。没有依赖时，箭头右侧为空。测试失败时会列出违反约束的源码位置。

```powershell
cargo test --manifest-path rust/Cargo.toml -p ai-daily-report --locked --test architecture_contracts -- --show-output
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

| 编译入口 | 顶层模块 | 单列根定义 | 子模块及根定义节点（0 环） | 包内顶层依赖边 | 显式工作区跨包引用 |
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
