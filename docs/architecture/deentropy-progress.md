# 架构降熵优化进度与度量台账

## 四轮治理与任务池（2026-12-06）

隔离分支 `codex/arch-20261206` 从 `99114f89` 创建。该提交的独立源码副本在 Windows x64 上完成双程序与示例构建，固定哈希的 PDFium 参与验证。Rust 工作区基线为 433 项通过、0 项失败、8 项按项目约定忽略。

| 工作项 | 发现与验收依据 | 进度 |
| --- | --- | --- |
| 架构检查覆盖面 | Cargo 自动发现新的二进制入口，构建目标类型决定入口层级。物理路径清单同时用于行数和所有者检查 | 4 个正式入口通过，额外入口触发预期失败。临时包中的 `src/bin/tool.rs` 验证分层，`2db305b0`、`c5a0bd2d` |
| 个人日报时限 | 核对 270 秒工作时限、300 秒总时限、计划任务 5/6 分钟分界和历史配置 | 42 项定向测试通过，`2edd8e78` |
| 模型容量 | 配置检查、任务计划、请求规划对两个可选字段的四种组合采用同一判断 | `0f1b4321` |
| 数据库待处理记录 | 三个读入口共享排除条件，保持回滚范围和恢复顺序 | `3877ac16` |
| 解析标签与架构覆盖 | 61 个历史字符串及重导出关系有独立契约测试 | `df363055`，Cargo 入口覆盖见 `2db305b0` |
| 历史压缩工具 | 清单、回退预检及实际处理共享检查点，各遍独立计数 | Python 回归 110 项通过，`5552622d` |
| PDF 页观察 | 协议和缓存共享检查顺序与首个文字页。缺少观察记录的旧缓存提前返回未命中，10,000 页窗口的校验实测零堆分配 | `4b492636` |
| 历史提示词 | 七份模板各有固定的基线指纹，涵盖两种换行。临时改动一个模板字符能触发对应的用例失败 | `9f903051` |
| 报告模式 | 个人与历史证据配置分别请求日报和健康任务计划。历史证据配置请求日报按约定返回 `FEATURE_RETIRED`，其余三组成功。四组的标准输出、错误输出和退出码与参考程序一致 | `55be10e9` |
| Windows 任务回读 | 11:00 提前一天且 23:00 推迟一天时识别日期差异。提前生效、顺序颠倒、重复定义及等价时区均有替身验收 | `d725c995` |
| 依赖图与状态所有权 | 四个编译目标导出全部节点、依赖及源码位置；架构地图给出七类状态各自的写入、恢复和核对入口 | `8262a6ac` |
| 类型别名与规则归属 | 配置模式、SQLite 打开及固定时区的所有者检查识别显式类型别名。真实健康模块的越界反例被拒绝。独立复核的 10 个用例覆盖分组与相对导入、不同来源的同名类型及泛型遮蔽 | `3e7f73e9` |

本轮离线验收记录位于工作树的 `.artifacts/arch-deentropy-20261206/`。现行状态及持久化载体见[架构地图](deentropy-map.md)，产品取舍见[决策记录](deentropy-adr.md)。

### 验收结果

| 范围 | 实测结果 |
| --- | --- |
| Rust 工作区 | 基线 433 项通过、0 失败、8 忽略。最终 447 项通过、0 失败、8 忽略，含下列 26 项架构契约。另行运行的 2 项示例测试均通过 |
| 架构契约 | 基线 23 项，最终 26 项通过。额外产品入口、经宏生成枚举形成的循环，以及在健康模块重新判断个人模式的反例，均触发对应门禁 |
| 完整依赖图 | 4 个产品入口，156 个子模块及根定义节点，626 条编译目标内依赖，循环为 0。对工作区库目标的 51 条显式引用中，11 条由程序引用同包的库，40 条跨包。全部 677 条边均能定位到源码 |
| 生产 Rust 源码 | 134 个文件，31,797 行。基线为 31,780 行，现有 31,800 行门槛尚余 3 行 |
| 原生构建 | 格式、全目标严格 Clippy、可选 OCR 编译、配套双程序及示例构建均通过。离线严格自检返回数据库和扫描器正常，3 份模板一致，模型调用 0 |
| 历史与 PDF | 3 份历史输入回放的正文、附件和调用台账全部一致。真实 PDF 工作进程的首次解析、缓存命中和快照回放通过 |
| Python | 4 组标准库回归共 110 项通过。最终解析器身份的 6 项专项另行通过 |
| Windows PowerShell 5.1 | 运维 58、健康通知 133、日报调度 6、个人任务 7、回退 10，合计 214 项通过。真实计划任务变更为 0 |

### 材料与历史兼容

参考程序与候选程序使用相同的六份合成文件及其哈希清单。两边均解析、冻结并送入本机模型替身 9 项事实，附件中 9 项原文位置全部正确。正文引用 8 项，另 1 项按用例保留为补充依据。两次新生成的正文均为 1,826 字节，附件均为 17,587 字节。逐行核对后，附件只有 30 处观察时间不同，正文只有对应的附件链接不同。两次远程请求均为 0。

独立回放另取三份历史合成输入（v5、v6、v6）和当时已审计的响应。直接比对保存的正文、附件和调用台账。该测试中的传输替身会在任何新请求之前终止测试。

### 待确认

本轮任务池内可在既有契约下实施的高价值改动均已完成。剩余四项涉及产品选择或历史资产的处置授权。

| 待确认事项 | 决定会影响什么 |
| --- | --- |
| 个人日报是否采用短于 5 秒的报告锁等待值 | 配置可保存 0.25 秒。个人日报启动和运行期间的报告锁最多等待 5 秒，同时受剩余工作时间约束。采用更短设置会改变同时运行时返回忙碌的时间 |
| 配置默认值和示例是否统一 | 扫描范围、模型容量等默认值会改变设置指纹及旧缓存命中 |
| 哪些历史脚本、样本和构建资料可以退场 | 需明确可删除的范围，以及历史复核和恢复需要继续保留的材料 |
| 如何调整解析器构建身份 | 变更参与指纹的文件或计算方法后，需要按新身份配套发布程序和工作进程 |

各项的兼容依据见[本轮决策](deentropy-adr.md#四轮治理决策2026-12-06)和[三轮事项状态](deentropy-adr.md#三轮待确认事项deferred--product--authorization-required)。

本轮复审还核对了三处容易误合并的实现。搜索索引依赖已写入的片段位置，保留清理要保护跨代引用，各自保留原事务次序。发布脚本的必需模板清单与程序的编译内嵌模板独立校验，可发现缺失的包内文件。健康文件锁需要与 PowerShell 的整文件独占打开配合，报告库使用的字节锁有不同的互斥对象。

## 三轮系统治理与度量台账（2026-12-05）

本轮隔离工作树分支为 `Aspirin86942/arch-deentropy-20261205`，基于本地 `main` 提交 `8e1ae9cc`（完整保留 `75d4cfd0`–`8e1ae9cc` 运维加固），未改动本地 `main`、运行配置、数据目录、历史恢复包或正式 Windows 计划任务。

### 批次执行与提交清单

| 批次 | 提交 | 主题 | 变更规模 | 关键治理成果 |
| --- | --- | --- | --- | --- |
| Batch 1 | `328f7f7e` | 个人存储契约与保留期边界 | 26 文件（+789 / -413） | 封装 `processing_cache` 布局/锁与 `snapshots` 文件名语法；修复 `store/personal` UTC 比较与微秒边界、UNC 路径前缀及 `BACKUP_PATH_REDIRECTED`；打破 `store/periods <-> store/reports` 环并统一 `PERSONAL_RUN_MARKER` |
| Batch 2 | `f6836adb` | 冻结个人日报规划、执行与渲染解耦 | 38 文件（+2908 / -2664） | 解除 `model/` 三向环；拆分 `run/personal/{mod,input,legacy,transport}` 与 `InputFormat`；`active_template!` 单点嵌入；统一附件/传输/URL/范围规则；删除 6 组核实死代码 |
| Batch 4 | `9af319d4` | 解析审计、路由与来源校验统一 | 47 文件（+935 / -826） | 删除平行 `TextOutput` 并统一至 `AuditTextBuilder`；规范 `ErrorCode`/`DiagnosticStage`/`ParserBackend`；跨三包收口 `strip_verbatim_prefix`/`file_identity_sha256`/`valid_sha256`；删除 `ReportSource::from_scan` 切断 `reports -> scan`；净减 99 行 |
| Batch 3 | `13f8d08f` | 检索、发布与命令分发解耦 | 21 文件（+881 / -820） | 拆分 `search/{types,extract,render}` 消除子模块环；`infra::fs::write_immutable_file` 切断 `publish -> processing_cache`；强化 RO/RW SQLite 重定向拦截；统一锁获取与 `main.rs` 分派；净减 6 行 |
| Batch 5 | `8d6c983a` | 三包内部子模块全量消环 | 82 文件（+5042 / -4810） | 提取 13 个薄叶模块，三个 Rust Crate 四个编译入口共 156 节点全部降至 **0 环**；`ScanCache::check_existing` 收口扫描索引健康检查；更新 `rust/parser-inputs.json` 纳入 `run/app.rs` |
| Batch 6 | `f004a545` | Windows 发布、历史维护与测试工具收敛 | 32 文件（+843 / -869） | 统一 `scripts/release_common.ps1`（14 份脚本纯 ASCII 无 BOM）与 `prepare_rust_dependencies.ps1`；提取标准库 `scripts/_historical_artifact_common.py`；提取 Rust `tests/support/http_stub.rs`，修复 `--examples` 并删除 `store/locking.rs`；净减 26 行 |
| Batch 7 | `91aa3bfc` | 子模块零环、跨工具链 SSOT 与 Windows CI 门禁 | 7 文件（+1093 / -360） | `architecture_contracts` 扩至 23 项（156 节点子模块无环、分层收紧、`31,800` 行上限、模板/依赖/示例配置/ASCII 同步检查）；补全 `.github/workflows/rust-gates.yml`；修正 `docs/contracts/scanner-context-v1.md` |
| Batch 8 | `HEAD` | 架构活文档更新与全链路独立终验 | 3 文件 | 更新 `deentropy-map.md`、`deentropy-adr.md`（ADR-019..025 + 4 项待确认）与本台账，完成全量 Rust / OCR / Python / 合成事实 / Windows PowerShell 独立复验 |

### 三轮基线 vs 最终独立验收度量

| 门禁 / 指标 | 基线（`main` `8e1ae9cc`） | 最终分支（`Aspirin86942/arch-deentropy-20261205`） |
| --- | --- | --- |
| 顶层模块环（4 编译入口） | 0 环（仅顶层检查） | **0 环**，且收紧 `reports ↛ scan`、`publish ↛ processing_cache`、`snapshots` 白名单 |
| 子模块及根定义环（Tarjan AST） | 未受门禁保护（三包存在多处内部环） | **0 环**（4 入口共 **156 节点**：`daily_parsers` 40、`daily_report` 库 94、入口 9、`pdf_worker` 13） |
| 生产源码行数 / 门禁上限 | 31,365 行 / 111 文件（上限 31,906） | **31,780 行 / 134 文件（上限收紧至 31,800）** |
| `architecture_contracts` 架构契约测试 | 14 通过、0 失败 | **23 通过、0 失败** |
| Rust 工作区测试（`--workspace --locked`） | — | **433 通过、0 失败、8 按仓库规则忽略**（另含 `--examples` **2/2**、历史保留包 `v2_frozen_replay` **3/3** 逐字节一致） |
| Rust 格式、严格 Clippy、OCR 编译、双程序构建 | 均通过 | **`fmt --check`、`clippy -D warnings`、`pdf_worker --features ocr --all-targets`、`--bins --examples` 全部通过** |
| Python 标准库回归（4 组 unittest） | 104 项 | **109 通过、0 失败** |
| 合成事实端到端验收（`verify_rich_facts.py --require`） | 9/9 | **9/9 原文位置全命中，远程请求 = 0** |
| Windows PowerShell 5.1 隔离回归（5 套） | 37 + 124 + 6 项 | **`windows_operations` 46/46、`windows_health_notify` 133/133、`windows_daily_scan` 6/6、`personal_operations` 7/7、`windows_kernel_rollback` 10/10（合计 202/202，另有 Batch 6 临时发布包验证 `windows_release` 8/8）；实际计划任务变更 = 0；14/14 脚本纯 ASCII 无 BOM** |

三轮登记的 4 项议题中，部署切换已于 2026-12-05 完成。其余 3 项涉及默认配置、历史资产和构建身份。[三轮事项逐项状态](deentropy-adr.md#三轮待确认事项deferred--product--authorization-required)

---

## 二轮治理与任务池（2026-11-30）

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
