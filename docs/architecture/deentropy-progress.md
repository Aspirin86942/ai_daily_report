# 架构降熵优化进度与度量台账

## 本轮治理与任务池

分支 `codex/architecture-governance` 从 `b6317659` 创建。基线使用该提交的 Git 导出副本，在 Windows x64 上构建配套的两个程序和示例。固定哈希的 PDFium 参与本地测试。Rust 工作区基线为 **377 项通过，8 项按项目规则忽略**。

| 工作项 | 要解决的问题 | 验收依据 |
| --- | --- | --- |
| 扫描与个人补充的限制 | 个人配置与直接扫描共用并发和时限规则，缓存与解析共用单文件限额，调度和证据共用总额；`PdfRuntime` 随扫描文件类型维护 | 显式单并发、历史配置指纹、8,003 字节补充、超限拒绝及冷暖缓存测试 |
| 报告库与搜索 | `81fe5fc7` 收口日、周、月表映射、索引版本和报告正文查询 | 九个历史触发器定义的固定摘要、旧表缺列、只读文件和并发事务测试 |
| 冻结运行恢复 | `f684cc02` 把恢复校验及最终计划提交归入同一私有类型 | 快照路径或哈希变化时均在模型调用前失败；3 份历史合成输入离线回放，正文与附件字节一致 |
| 附件材料渲染 | `641e58fc` 将两个版本共享的标题索引、重复原文和范围显示归入材料渲染器 | 同一合成输入的详细版与限长版附件分别保持 2,552 和 2,505 字节及原始 SHA-256 |
| PDF 子进程与缓存 | `ddef729d` 消除四模块环，`737a9a78` 共用损坏与加密的分类 | 真实子进程、首次解析、普通缓存和快照回放；含 OCR 功能的代码通过编译检查 |
| 构建身份 | `bed38074` 让新增的源码与模板触发 Cargo 重算指纹 | 未引用文件的新增与删除、解析输入修改与恢复均以真实增量构建验证 |
| 入口与业务模块 | 搜索和健康输出脱离命令行类型，`2bad86c6` 让保留清理独立于日报编排 | 帮助与错误输出字节、旧 Rust 调用签名、保留锁与清理顺序 |
| Windows 验收入口 | `031c8d9a` 将完整工作区测试接入 CI，`32f81ad3` 恢复新旧扫描缓存的合成事实验收 | 固定 DLL，完整 Rust 与 Python 回归，真实日报命令和本机模型替身 |
| 架构检查 | `a04de615` 对四个编译入口提取生产代码依赖，每个顶层模块都需归层 | 正反例、当前源码依赖图和同一基线下的双算法计数，见[依赖图复核方法](deentropy-map.md#如何复核当前依赖图) |

### 最终门禁

| 检查 | 原提交 `b6317659` | 当前分支 |
| --- | --- | --- |
| Rust 工作区测试 | 377 通过、0 失败、8 忽略 | 397 通过、0 失败、8 忽略。另以所需夹具运行历史回放与真实 PDF 缓存测试，两项均通过 |
| 顶层依赖 | 旧检查遗漏 PDF 四模块环和三条方向违规 | 14 项架构检查通过，四个入口均无检出的循环和分层违规 |
| 同口径生产源码 | 30,979 行 | 31,128 行，增加 149 行；限额 31,906 行，余量 778 行 |
| Python 标准库回归 | 102 项 | 104 项通过 |
| Rust 格式、严格 Clippy、配套构建 | 均通过 | 均通过；两个可执行程序和三个示例完成构建 |

可选 OCR 功能另通过 `cargo check --manifest-path rust/Cargo.toml -p pdf_worker --features ocr --all-targets --locked`。本次运行验证采用默认关闭 OCR 的程序。以上门禁均为本机 Windows x64 实测。

### 离线兼容验收

同一组合成文件包含 9 项可核对事实。第 9 项按设计只作补充依据。下表使用各版本的正常日报命令、同一个本机替身和隔离数据库。当前与保留的详细版均通过严格验收，历史 v5 用于复核当时的覆盖水平。

| 冻结输入与程序 | 解析 | 冻结 | 进入请求 | 正文 | 附件 | 位置正确 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| v5，2026-11-12 保留包 | 4 | 4 | 4 | 3 | 3 | 3 |
| v6，2026-11-21 详细版保留包 | 9 | 9 | 9 | 8 | 9 | 9 |
| v7，当前工作树 | 9 | 9 | 9 | 8 | 9 | 9 |

三个程序各调用本机 HTTP 替身一次，远程请求为零。另用保存的 v5 和两份 v6 输入及已审计响应回放，逐字节比对原保存的正文和附件，并核对调用账本。需要产品决策的事项及其影响见[待确认清单](deentropy-adr.md#本轮待确认)。

在测试配置上运行 `doctor --strict`，数据库正常、3 份模板与编译字节一致、模型调用为 0。Windows 调度替身执行了 37 项运维检查、124 项健康通知检查、6 项日报调度检查以及个人配置检查。实际任务变更数为 0。工作区的 `.artifacts/governance` 保存本地验证日志、合成数据库及构建前基线。归档、发布与恢复包的运行状态继续由[部署记录](../current-state.md)维护。

### 上一轮记录

- **隔离工作树**：`.worktrees/arch-deentropy-20261129`
- **分支**：`refactor/arch-deentropy-20261129`（基于 `main` 提交 `b69a04a4`）

## 1. 度量基线 vs 收敛目标

| 指标 | 基线（`b69a04a4`） | Batch 0 | Batch 1 | Batch 2 | Batch 3 | Batch 4 | Batch 5 | Batch 6（最终） |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `daily_parsers` 模块 SCC 环数 | 1 | 1 | 0 | 0 | 0 | 0 | 0 | 0 |
| `daily_report` 模块 SCC 环数 | 1（12 模块） | 1 | 1 | 1（4 模块） | 0 | 0 | 0 | 0 |
| `pdf_worker` 模块 SCC 环数 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |
| 工作区非测试源码行数（不含 `tests/` 与 `tests.rs`） | 29,731 | 29,731 | 29,730 | 29,696 | 29,697 | 29,939 | 30,073 | 30,073 |
| 工作区 `cargo test` 通过数 | 367 | 370 | 370 | 372 | 372 | 372 | 373 | 377 |

## 2. 批次执行日志与任务池

- [done] **Batch 0**：建立隔离工作树 `.worktrees/arch-deentropy-20261129`、架构地图与 ADR 文档、基线特征测试（`architecture_baseline.rs`）及全量门禁基线验证。
- [done] **Batch 1**：打破 `daily_parsers` `contract <-> settings` 环，验证 `test_parser_content_identity.py`。
- [done] **Batch 2**：提取 Layer-0 `infra`（`fs`、`json`、`locking`、`sqlite`）与 `types` 系统常量，删除 `maintenance/files.rs` 与重复工具实现，`daily_report` SCC 从 12 模块收敛至 4 模块。
- [done] **Batch 3**：切断 `processing_cache -> config`、`reports <-> evidence`、`reports <-> model` 环（并删除 `model/contracts.rs`），三大 Crate 实现 **0 模块环（0 SCCs）**。
- [done] **Batch 4**：建立 `store::queries` 与元数据键前缀常量单一真相来源，迁移 `health`、`operations`、`personal_recovery`、`maintenance/retention`、`operations/rollback` 消除跨层原始 SQL 与重复有效摘要谓词。
- [done] **Batch 5**：将 `operations.rs` 拆分为 `operations/{mod,task_plan,doctor,scheduled_log,rollback,personal_log}`，将 `config.rs` 加载与校验/指纹拆分为 `config/{load,validate}` 并纳入 `rust/parser-inputs.json`，分解 `model::execute_frozen`、`maintenance::retention::cleanup`、`health::check`（提取 `processing_cache::measure_directory_bounded`），清理 `ReportError::retryable()` 4 个已废弃错误码。
- [done] **Batch 6**：新增可执行架构契约测试 [`rust/daily_report/tests/architecture_contracts.rs`](../../rust/daily_report/tests/architecture_contracts.rs)（强制 0 SCC、6 层单向边界、Single Source of Truth 与 31,000 行上限）与 CI 工作流 [`.github/workflows/rust-gates.yml`](../../.github/workflows/rust-gates.yml)，完成全量 Rust + Python 回归验证。
