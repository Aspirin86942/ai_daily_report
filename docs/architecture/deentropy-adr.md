# 架构降熵决策记录（ADR）与待确认事项

## 续轮决策

判断一个抽象是否值得保留时，检查移除它后，调用方是否还要分别处理相同的状态、顺序或错误。附件渲染与冻结输入恢复都用这个问题划分责任。[John Ousterhout 的软件设计课程讲义](https://web.stanford.edu/~ouster/cgi-bin/cs190-winter18/lecture.php?topic=modularDesign)

### ADR-007　扫描与补充输入共用实际生效的限制

个人配置在计算指纹前写入生效值，直接扫描入口则在校验原始设置后生成执行配置。两个入口都使用 `scan::config` 的并发和时限规则。显式设置一个工作线程继续有效。文件材料的总字符数归 `types::MAX_FILE_CHARS`，单文件解析的字符数归 `scan::config::MAX_PARSED_FILE_CHARS`。扫描缓存使用同一个单文件值检查字符数并计算最大 UTF-8 字节数。

`personal_notes` 只接收补充目录、目标日期和命令行补充。它按 `MAX_USER_CHARS` 合并去重后的段落，读取文件时另计可选的 UTF-8 字节顺序标记。这样可以在容量边界保留四字节字符，并在解码前拒绝超长文件。复用原扫描配置、报告类型和调用入口足以表达规则，新增通用配额服务会要求调用方额外传入单位和策略。

### ADR-008　报告库拥有可检索表的定义

`store` 统一定义日、周、月报的表名、主键和类型。写入、版本触发器和搜索都使用这份映射。搜索保留索引事务，再从同一个只读报告库事务取版本、统计和正文。更换搜索索引或调整排名不需要修改报告表。九个原有 SQLite 触发器须逐字匹配历史定义，测试固定了它们按名称排序后的摘要。

### ADR-009　冻结输入跟随指定运行恢复

`FrozenPersonalInput` 将数据库里的运行、快照路径、哈希和经过校验的输入绑定在一起。刚保存的输入只有在数据库仍指向它时才能复用。最终计划写进快照并提交数据库后，原材料才可回收。把这段转换放进私有类型后，日报生成与恢复共用同一顺序。旧输入版本、提示词和请求序列化仍由原实现处理。

### ADR-010　共享附件原文保留两套版式语义

两种排版都需要按实际打印顺序记住原文和同文件标题。每份附件独占一个 `MaterialRenderer`，它同时管理查找表、锚点和范围。历史详细版决定引用顺序与可裁减的补充材料。当前限长版决定正文预留空间，并根据冻结模板是否支持引用来打印重复原文。搜索复用原始范围与紧凑范围的格式化方法。两个调用方分别维护索引会再次分散首次引用规则，合并两种排版则会改变历史字节。

### ADR-011　让 PDF 读取器依赖它使用的能力

错误和 PDFium 诊断映射归 `pdf_worker::error`，读取时限检查归 `source`，有效文字分类归 `excerpt`。入口只负责协议和读取器生命周期。首次响应、缓存和回放共用 `PdfNegativeKind` 的损坏和加密分类。缓存还要求原诊断来自解析阶段。这样既能重用相同的判定，也能保留协议与落库验收的不同要求。

### ADR-012　业务入口使用所需输入

健康输出格式和查询类型在共享类型中定义，命令行保留原有公开名称。搜索只消费查询、范围、类别、来源、数量和重建选项。保留清理只借用策略、范围标识、报告库、快照与可选的处理会话。应用负责提供这些资源，清理过程独立执行锁、校验和数据库更新。

### ADR-013　用实际构建和 CLI 约束开发工具

应用构建身份监听源码、模板目录及文件。临时 Cargo 工作区用真实构建脚本增删未引用文件，校验两种构建指纹。Windows 自动检查使用同一对程序、固定 PDFium、完整 Rust 测试和 Python 回归。合成文件通过日常 CLI 生成日报，本机模型替身从该运行的冻结输入读取版本。验收工具分别读取当前和历史扫描缓存的真实列，并逐项检查正文、附件和来源位置。

### ADR-014　按 Rust 语法检查顶层模块

四个编译入口分别从实际模块声明建图，按语法区分条件编译的测试与产品代码，记录依赖的首个源码位置。新顶层模块需要声明所在层。日报使用六层，解析库和 PDF 子进程使用各自的层级。检查包间方向以及包内循环，同层依赖也参与循环检查。测试使用锁文件里已有的语法解析库。显式路径、根定义、具名重导出、直接通配导出、Clap 属性和常用宏有回归样例。多级通配导出、未知宏生成的代码、动态调用及子模块内部关系还需结合编译和行为证据核对。

用新检查回看 `b6317659`，可见旧检查漏掉的 PDF 四模块环、`health → cli`、`search → cli` 和 `maintenance → run`。这些依赖均通过迁移调用方解除。旧算法在 `scan/scheduler.rs` 遇到中间的测试属性即停止，基线只计 25 行。新算法在同一提交计为 1,002 行。全库基线因此从 30,073 行校正为 30,979 行，其中也包括其他文件的增减。新上限 31,906 行沿用原定的 927 行余量。度量同时计入注释与空行。

### ADR-015　附件来源压缩仅在区间真正重叠或相邻时合并

`reports::personal::material::compact_ranges_label` 原先只按 `group.start <= prev.end` 合并相邻区间，遇到同一标签和列范围下的部分倒序、不相交来源行（例如先 `[16, 17)`、后 `[4, 5)`）时会吞掉较早行并错误扩展结束边界。现改为双向重叠/相邻条件 `group.start <= prev.end && prev.start <= group.end`，并用 `min(start)` 与 `max(end)` 更新合集。所有单调递增顺序及已发布历史附件保持逐字节不变，同时保留不相交倒序来源行号并正确合并倒序重叠区间。

### ADR-016　搜索解码原文 `&#13;` 实体并触发派生索引 v6→v7 升级

`reports::source_verbatim` 在生成 `<pre><code>...</code></pre>` 时先做 `&` 转义再把 `\r` 编码为 `&#13;`；[`search::attachment`](../../rust/daily_report/src/search/attachment.rs) 此前只解码 `&amp;/&lt;/&gt;`，导致含回车（`\r\n` / `\r`）或字面文字 `&#13;`（编码为 `&amp;#13;`）的引用块无法与原文精确匹配。现先将真实回车实体 `&#13;` 解码为 `\n`，再执行 HTML 转义解码（保留字面 `&amp;#13;` -> `&#13;`），并将 [`search::INDEX_VERSION`](../../rust/daily_report/src/search.rs) 升至 `"7"`，使现有 `report_search.sqlite3` 在下次检索时自动无损重建。

### ADR-017　计划日志写入失败采用独立退出码 `3`

当 `daily --scheduled` 或 `health --scheduled` 已产出业务结果（或报告已写出）但 `append_scheduled_log` 写入失败时，`main.rs` 使用独立退出码 `3` 并向 `stderr` 输出带 `"phase":"scheduled_log"` 的结构化错误；若 `daily --scheduled` 本身失败且日志写入也失败，仍保留原业务错误与退出码 `1`，仅向 `stderr` 额外记录日志错误。`3` 避开 `health` 的业务状态码集合 `{0, 1, 2}`，使 [`scripts/health_notify.ps1`](../../scripts/health_notify.ps1) 在 `warning`（期望退出码 `1`）场景下仍能准确识别 `HEALTH_PROGRAM_FAILED`（`execution_status=failed`，脚本退出码 `4`）并保留原始健康报告。

### ADR-018　统一历史存储维护的计划任务窗口守卫

[`scripts/deduplicate_historical_artifacts.py`](../../scripts/deduplicate_historical_artifacts.py) 移除独立的 PowerShell 模糊匹配查询，直接复用 [`scripts/compress_historical_artifacts.py`](../../scripts/compress_historical_artifacts.py) 的 `_check_task_window` 与 `_check_cutoff`（精确核对 `AI Daily Report` 与 `AI Daily Report Health` 两项任务、固定 `powershell.exe` 路径、空 `stderr`、`state == 3` 及扣除查询耗时的 300 秒 UTC 截止窗口），并在每次 `apply_one` / `rollback_one` 替换文件前复检截止窗口。

### 本轮待确认（已全部确认解决）

| 事项 | 确认结果与架构决策 |
| --- | --- |
| 附件中的倒序来源范围 | [done] 见 ADR-015；仅在区间双向重叠/相邻时合并，兼容既有递增区间字节。 |
| 搜索具有回车的重复原文 | [done] 见 ADR-016；解码真实 `&#13;` 并保持字面 `&#13;`，`INDEX_VERSION` 升至 `"7"` 自动重建派生索引。 |
| 计划日志写入失败 | [done] 见 ADR-017；业务成功后日志写失败退出 `3`，不掩盖日报失败（`1`）或健康 `warning`（`1`）。 |
| 历史维护的调度窗口 | [done] 见 ADR-018；压缩与去重共用 `_check_task_window` / `_check_cutoff` 单一实现并逐文件复检。 |

### 上一轮决策

本文档记录分支 `refactor/arch-deentropy-20261129` 中的关键架构收敛决策及 Deletion Test 依据。

## ADR-001：消除 `daily_parsers` 中的 `contract <-> settings` 双向环

- **背景**：`rust/daily_parsers/src/settings/mod.rs` 重导出 `crate::contract::SourceGuardKind`，而 `contract/mod.rs` 依赖 `settings` 中的校验原语与解析配置结构，构成 2 模块 SCC。
- **决策**：将 `SourceGuardKind` 定义迁移至 `settings/mod.rs`（作为扫描源校验基础枚举），在 `contract/mod.rs` 中保留 `pub use crate::settings::SourceGuardKind;`。
- **Deletion Test**：移除 `settings -> contract` 这条仅服务重导出的反向边后，`contract`、`office`、`text`、`pdf_wire` 对 `settings` 形成单向 DAG，消除循环依赖且零外部签名破坏。
- **兼容影响**：`daily_parsers::contract::SourceGuardKind` 与 `daily_parsers::settings::SourceGuardKind` 均保持可用；同步通过 `tests/test_parser_content_identity.py` 验证构建身份。

## ADR-002：提取 Layer-0 `infra` 叶模块并收口 `types` 系统常量

- **背景**：`snapshots`、`store::locking`、`maintenance::files`、`operations::display_path`、`processing_cache::normalized`、`reports::data::sha256`、`health::quick_check_yielding` 等通用基础设施分散在各业务模块中，引发了 `daily_report` 12 模块互锁成环，且同一语义存在 2–5 份平行实现。
- **决策**：建立严格零内部依赖（仅允许 `crate::ReportError` 与外部 crate）的 `daily_report::infra`（`fs`、`json`、`locking`、`sqlite`）；将通用系统标识/时区/数据库文件名/配额常量收敛到 `types.rs`，在 `AppConfig` 提供 `reports_db_path()` 等规范路径访问器，并删除 `maintenance/files.rs`。
- **兼容边界**：`snapshots.rs` 与 `store/locking.rs` 仅为外部集成测试保留轻量 `pub use`（内部源码禁止回指）；`scripts/health_notify.ps1` 依赖 `logs/.health-publish.lock` 的 OS `File::try_lock()` 共享模型，因此 `.health-publish.lock` 不迁入 `ReportLock`。

## ADR-003：打破 `daily_report` 剩余模块环（12 模块 SCC -> 0 环）

- **背景**：提取 `infra` 后，仍有三条环边阻碍严格分层：`processing_cache -> config`、`reports <-> evidence`、`reports <-> model`（其中 `model/contracts.rs` 仅 5 行）。
- **决策**：
  1. `ProcessingSession::acquire` 直接接收 `data_dir: &Path`（迁移唯一调用方 `run.rs` 与测试 `personal_pipeline.rs`），彻底切断 `processing_cache` 对 `config` 的依赖。
  2. 将 `EvidenceRef` 数据结构从 `evidence.rs` 移入 `reports/data.rs`（`evidence.rs` 保留公开 `pub use` 给外部测试），消除 `reports -> evidence`。
  3. 删除 5 行的浅层文件 `model/contracts.rs`，将其常量/错误辅助收口入 `model/mod.rs`，在 `reports/period.rs` 使用局部辅助消除 `reports -> model`。
- **Deletion Test**：删除 `model/contracts.rs` 与 `processing_cache -> config` 转发依赖后，复杂性并未扩散到调用方，反而使每一层的构建测试均可独立于上层存在。

## ADR-004：在 `store::queries` 收口 `reports.sqlite3` 元数据键与只读查询

- **背景**：`health.rs`、`personal_recovery.rs`、`operations.rs` 与 `maintenance/retention.rs` 各自直接对 `reports.sqlite3` 书写原始 SQL 与 `personal_run:` / `personal_calls:` / `personal_summary:` 字符串键；其中“已发布有效个人日报”的 JSON 判定 SQL 谓词在 `health.rs` 内重复出现两次。
- **决策**：在 `store/queries.rs` 与 `store/personal.rs` 建立唯一的元数据键常量与只读查询函数（参数接收调用方的 `&Connection` 或只读事务），保持连接与事务边界清晰的同时实现 Single Source of Truth 与 Locality of Change。

## ADR-005：按业务职责重构 `operations`、`config` 与超长流程函数

- **背景**：`operations.rs`（477 行）混杂 Windows 任务 XML 计划、环境/模型自检 `doctor`、定时 JSONL 日志、`display_path` 四类职责；`config.rs`（753 行）混杂配置结构、多源 YAML/ENV 合并加载与校验指纹；`model/mod.rs::execute_frozen`（166 行）、`maintenance/retention.rs::cleanup`（241 行）与 `health.rs::check`（175 行）存在过深嵌套与长流程耦合。
- **决策**：
  - 将 `operations.rs` 拆为 `operations/{mod.rs, task_plan.rs, doctor.rs, scheduled_log.rs, rollback.rs, personal_log.rs}`，仅在明确边界拆分，不引入浅转发层；
  - 将 `config.rs` 的加载与校验/指纹拆入 `config/{load.rs, validate.rs}` 并更新 `rust/parser-inputs.json` 保证 `PARSER_CONTENT_IDENTITY` 完整覆盖；
  - 将 `execute_frozen`、`cleanup`、`health::check` 抽分为清晰的私有阶段方法，并将处理缓存字节遍历收敛为 `processing_cache::measure_directory_bounded` 单一实现；
  - 核查 `ReportError::retryable()` 列表并明确标注各状态码来源（`MODEL_TIMEOUT` 等由 `TransportFailure::code()` 动态产生而非字面量 `ReportError::new`）。

## ADR-006：可执行的架构契约测试与 CI 门禁

- **决策**：在 `rust/daily_report/tests/architecture_contracts.rs` 中将模块无环检查（Tarjan SCC）、分层方向约束、Single Source of Truth（`FixedOffset::east_opt`、verbatim 前缀、DB 文件名、`personal_*:` 键、裸 `open_with_flags` 禁用）与非测试代码行数上限固化为 `cargo test --workspace --locked` 的自动门禁，并补充 `.github/workflows/rust-gates.yml`。

---

## 待确认事项（Deferred / Product Decision Required）

以下事项涉及部署决策或历史基线清理，在本隔离治理分支中仅登记、不擅自执行：

1. **合并与新发布包部署**：[done] `refactor/arch-deentropy-20261129` 已快进合并回 `main`（`c90302d0`），并完成 `.releases/rust-20261129-arch-deentropy-01` 构建、严格自检、计划任务切换、实跑健康核验与远端推送准备。
2. **历史离线脚本与基准产物退场**：[done] 经确认授权，`scripts/pdf_benchmark/`（9 个文件）已按原相对路径打包并校验 SHA-256 归档至 `.artifacts/pdf-benchmark-retirement-20261129/pdf-benchmark-scripts.zip`（索引 `archived.json`）后从工作树移除；`tests/fixtures/pdf_benchmark/` 与 `rust/pdf_extract_bench/` 按基线规则保留。
3. **本周周报草稿（`2026-11-23_2026-11-29`）**：CLI `weekly` 命令已按 `AGENTS.md` 永久退役，`data/weekly_drafts/` 无代码引用；目前 Phase 1 已补齐 `2026-11-25..27` 日报，如需生成本周 `2026-11-23_2026-11-29` 周报审核稿，可结合本周已发布的 `23`–`27` 日报按周会工作流单独触发。
4. **`config` 中的历史兼容字段**：`ReportProfile::Evidence`、`ArchiveSettings` 与 `matches_personal_fingerprint` 仍为历史 `report_runs` 冻结回放所必需，保持只读保留直至明确放弃历史库回放支持。
