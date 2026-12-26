# Windows 安装、任务与回退

v2 面向 Windows x64，主程序与 PDF 子程序使用静态 C 运行库。PDFium 按固定哈希加载。文本和 Office 直接在主程序内解析。

正式任务路径、配置、已完成验收及证据统一见[当前状态](current-state.md)。以下为安装、切换和回退说明。

v2 的 Windows x64 发布主程序在首次使用联网函数时加载系统网络与证书组件，历史查询可以直接打开本机数据库。延迟加载限于 Windows 系统目录，PDFium 仍由独立子程序从包内加载。[MSVC 延迟加载说明](https://learn.microsoft.com/en-us/cpp/build/reference/linker-support-for-delay-loaded-dlls?view=msvc-170)

## 云文件与 Excel 扫描

`scanner.cloud_files_policy` 默认是 `local_only`。Windows 上可改为 `on_demand`。扫描器先按日期、文件名、排除目录、扩展名、大小和候选名额筛选，再顺序读取需要取回的文件，由当前登录用户的同步客户端下载。正式运行和本地试扫使用相同筛选规则。扫描器不会设置“保持离线可用”，也不会进入离线目录或跟随链接。

下载会占用单文件和本次扫描的时间预算。每次读取前检查剩余时间，已经提交的系统读取仍可能阻塞。下载失败计入本次下载名额，记录该文件的缺口，继续处理可读文件。需要整目录常驻时，请在同步客户端单独设置“保持离线可用”，检查下载进度并为初次同步预留时间。标记已设置不代表已经下载完，也不能证明其他设备的改动均已上传。

已下载的云文件首次打开时，系统可能更新文件变更时间。启用按需读取后，扫描器会先读取这类文件的首字节，再建立解析缓存的文件身份。文件路径、大小、修改时间和读取前后的身份仍需通过校验。

### 文件扫描范围

下表对应 `config/settings.example.yaml`。已安装的任务继续使用各自的配置目录。

| 项目 | 示例上限 |
| --- | --- |
| 候选文件 | 每次 128 个，普通文件 80 MiB，`.xlsx` 单独为 200 MiB |
| Excel | 24 张工作表，每张最多 30,000 行、96 列，实际摘录按内容取样 |
| PDF | 每份 120 页，每次提取 12 份，合计预留 1,440 页用于分类 |
| Word | 300 段、30 张表，每表 75 行、18 列 |
| PowerPoint | 75 页 |
| 纯文本和日志 | 文本开头或日志末尾最多读取 384 KiB |

首轮 PDF 分类按照单份页数上限预留额度。例如希望 12 份 PDF 都能进入首轮时，`max_total_pdf_classification_pages` 需要覆盖 12 × 120 页。未使用的页数可在后续轮次回收。此设置不会打开图片识字。

`xlsx_max_file_size_mb` 可单独设为 1 至 200 MiB。省略时延续原行为，通用 `max_file_size_mb` 使用默认值 50 时允许 200 MiB 的 `.xlsx`，其他值取通用上限和 200 MiB 中的较小值。文件实际格式仍需通过相应的大小检查。

每份文件最多解析 800,000 个字符、10,000 个内容单元，读取位置最多保留 10,000 条，解析出处数据合计最多 4 MiB。一个内容单元可以是表头、单位、数据行或摘要。工作簿在解析和全日摘录分配时优先给各工作表保留原始记录的机会，再分配剩余额度。扫描器还会把 180,000 个单元格的取样额度分给各张探测过的工作表。单表可保留的行数取决于分得的额度和选取的列数。

示例中的 `scanner.text_max_chars` 为 800,000，`scanner.total_max_chars` 为 1,800,000。显式设置更小的解析、全日或上下文额度时按较小值执行。模型请求字节和上下文限制独立生效。

个人日报每次最多采纳 1,800,000 个文件字符，扫描时限 120 秒。正文和独立依据附件合计最多 10,000,000 个 UTF-8 字节，新日报正文最多 20,000 字。`PARSE_BOUNDED` 表示解析受限，`EXCERPT_BOUNDED` 表示摘录只保留部分解析内容。即使每张表都有摘录也不能据此进行全量对账。调整扫描策略或这些参数后，请重新核对任务配置和模型自检状态。

每次显式执行 `doctor --strict --check-model` 只发送一次内置虚构样例。响应无效时自检失败，正式日报的重试配置不变。

## 目录与配置

```text
D:/DailyReport/
  current.json
  releases/<version>/
    ai-daily-report.exe
    ai-daily-pdf-worker.exe
    pdfium.dll
    templates/  config/settings.example.yaml  scripts/  licenses/
    manifest.json
  shared/
    config/settings.yaml
    data/db/reports.sqlite3
    data/db/scan_cache_v4.sqlite3
    reports/  logs/  backups/
```

每个版本保存在独立目录。配置显式通过 `--config-dir` 传入；省略时只读取 EXE 旁的 `config`。配置中的相对路径始终以 EXE 目录为基准，正式安装建议全部填写绝对路径，避免升级后数据目录改变。

配置可沿用旧版的已知 Office 和 PDF 程序名称，v2 将它们映射到当前主程序和同包 PDF 子程序。旧库名映射到同目录的 `scan_cache_v4.sqlite3`。v3 扫描库保留供旧包使用，两版共用原报告业务库。自定义解析程序无法等价映射时，配置检查会指出对应字段。

## 包校验与自检

默认包关闭 OCR（图片文字识别）。构建可选 OCR 包时使用 `-WithOcr -OcrModelDirectory <模型目录>`，构建和包校验均核对权重、词表和许可证。

```powershell
./scripts/verify_windows_release.ps1 -BundleDirectory D:/DailyReport/releases/<version>
./ai-daily-report.exe --config-dir D:/DailyReport/shared/config doctor --strict | Out-Host
./ai-daily-report.exe --config-dir D:/DailyReport/shared/config daily --dry-run | Out-Host
```

包校验检查完整文件清单、大小与哈希，拒绝缺失、额外或被修改的文件。严格自检检查工作目录、输出目录、模板版本、报告库、扫描库、Office/PDF 同版握手与 PDFium；不发送模型请求。

安装日报任务前，先用 `task plan` 核对当前配置的 `model_check_verified`。为 `true` 时，复用同一报告库和配置重新部署无需再次调用模型。显式执行 `doctor --check-model` 仍会发送合成材料并产生模型费用。

报告库为每个通过自检的完整配置指纹单独保留一个成功自检的运行 ID。诊断明细超过 8 MiB 或保留满 30 天后，清理明细不影响验证结果。旧版仍有成功自检明细时可直接复用，清理该记录前会自动保留验证结果。如果旧版已清除全部成功自检明细，程序不会根据普通日报或调用次数推断验证成功。没有成功记录的配置仍需经授权验证。

## 计划任务

新安装示例采用 `personal` 每日扫描，日报应用预算 300 秒，最后 30 秒用于收尾，任务时限至少 6 分钟。扫描和解析在同一次日报运行内串行完成。时间检查约束程序主动启动的工作，Windows 文件系统调用卡死时由任务计划终止。日志记录正常应用退出；回读中 `267014` 表示调度终止，其他非零结果保留未知原因。外部强制终止前可能尚未完成保存。

日报和健康任务必须使用同一 profile、工作目录、处理目录与模型发送权限。安装器和回读脚本检查已有兄弟任务，拒绝 personal/evidence 或两种处理目录混用。两项任务使用当前生效配置，Worker 均指向同一候选包。

从旧任务组切换时，应在授权维护窗口保存现有任务 XML、配置、报告库一致备份及哈希，确认没有运行中的任务；按原归属移除旧 Collect、Parse 任务，再用现有安装脚本注册 Daily、Health 并逐个回读。当前程序已删除采集、补解析及归档出报入口。正式切换和真实模型自检须在对应授权内执行。

```powershell
./scripts/install_daily_task.ps1 -ProjectRoot D:/DailyReport/releases/<version> -ConfigDirectory D:/DailyReport/shared/config
# 核对计划后，已获准的注册操作使用 -Apply。
./scripts/install_daily_task.ps1 -ProjectRoot D:/DailyReport/releases/<version> -ConfigDirectory D:/DailyReport/shared/config -Apply
./scripts/install_daily_task.ps1 -ProjectRoot D:/DailyReport/releases/<version> -ConfigDirectory D:/DailyReport/shared/config -Kind health -Apply
./scripts/check_daily_task.ps1 -ProjectRoot D:/DailyReport/releases/<version> -ConfigDirectory D:/DailyReport/shared/config
./scripts/check_daily_task.ps1 -ProjectRoot D:/DailyReport/releases/<version> -ConfigDirectory D:/DailyReport/shared/config -Kind health
```

任务直接运行 `ai-daily-report.exe --config-dir "..." daily --scheduled`。个人日报每天上海时间 09:00 触发一次，汇总前一天；错过时间由 `StartWhenAvailable` 补执行，无登录触发、日内重复触发或失败自动重启。目标日已发布时快速返回且不调用模型。发布 EXE 使用 Windows 图形子系统，调度时不打开终端窗口；命令行调用保留标准输出与退出码。personal 调度日志位于 `log_dir/personal/scheduled-YYYY-MM-DD.jsonl`，evidence 保持 `log_dir/scheduled-YYYY-MM-DD.jsonl`。每条记录 kind、运行编号、目标日期、阶段、结果、错误码与耗时，错误包含 `message/retryable`。

健康任务 `AI Daily Report Health` 由 `scripts/install_daily_task.ps1 -Kind health -Apply` 注册，每日 11:00 与 23:00 运行 `scripts/health_notify.ps1`，启用 `StartWhenAvailable`，错过计划时间后在任务可运行时补执行。Rust 先原子写入 `log_dir/health-YYYY-MM-DD.json`；脚本通过 `health --scheduled --output <临时文件>` 读取 UTF-8 JSON、回读 Daily 和 Health 两个任务后通知。通知组件异常另存错误，健康文件保持。health 任务不要求模型检查记录。

PowerShell 调用发布 EXE 时接 `| Out-Host`，让 PowerShell 等待退出；机器 JSON 应显式按 UTF-8 解码。健康通知优先读取程序 `--output` 文件，避免 Windows PowerShell 5.1 按本地代码页转换 stdout。调度日志包含 execution_status、material_status、publication_status、errors、reason_codes；读取、解析或输入预算产生缺口时保留 partial，命令成功退出不表示所有材料均已覆盖。

沿用当前用户、普通权限、每日上海时间和 `IgnoreNew` 单实例策略。安装先核对归属，保存原 XML，注册后重新读取比较。读取结果不符合计划时禁用该任务并返回错误。仅改写版本指针不会修改计划任务；任务升级必须显式更新并核对直接 EXE 路径。

跨日升级时，若差异仅涉及执行程序、参数或工作目录，安装脚本在已有任务上替换执行动作，保留日报和健康检查各自的原始起始日期。安装预览与实际注册使用同一份定义，注册后按回退预演的规则核对静态字段。首次安装、触发时间或周期变更、起始日期晚于计划时，按新计划注册。

任务归属按持久配置的父目录生成。将配置从旧仓库移到新的安装根目录时，先保存并按原归属移除旧任务，再注册新任务，禁止绕过归属检查覆盖同名任务。

## 备份与回退

### v2 任务动作回退

切换前用独立目录保存两项任务的 XML、权限、启用状态、两个程序包的指纹，以及已校验的回退程序和脚本副本。业务主库另做 SQLite 一致备份。新旧配置可以共用一个目录。若另设候选配置目录，捕获时传入 `-CandidateConfigDirectory`。捕获时会核对两份配置实际打开的业务库、快照目录和发布目录，并把三处位置的指纹写入回执。

```powershell
./scripts/kernel_task_rollback.ps1 -PreviousRoot $previous -CandidateRoot $candidate -ConfigDirectory $config -BackupDirectory $receipt
./scripts/kernel_task_rollback.ps1 -Restore -BackupDirectory $receipt
./scripts/kernel_task_rollback.ps1 -Restore -Apply -BackupDirectory $receipt
```

第二条命令预览原任务动作。预览与实际回退都会由备份目录中的检查程序持有跨版本报告锁，核对旧包可接手的未完成运行。若旧程序可能重发结果未知的请求，命令以 `ROLLBACK_MODEL_OUTCOME_UNKNOWN` 退出并给出运行编号，任务动作和原账本保持原状。请核对该次请求的响应和冻结材料后再处理。

实际回退在持锁期间验证旧包与任务归属，恢复空闲任务的动作，先恢复健康检查，再启用日报，最后回读两项任务的动作、权限和启用状态。新回执目录中的 `scripts/kernel_task_rollback.ps1` 可以在候选安装目录丢失时使用。若动作替换中断，两项任务保持停用，可以用同一回执重试。运行后的新日报、附件和模型账本继续保存在原业务库。

### 历史版本回退记录

2026-11-12 的十倍材料扩容已切换至 `.releases/rust-20261112-material-range-10x-01`。配置、两项任务 XML 和数据库一致备份位于 `.artifacts/material-range-10x-20261112/deployment/before`，逐文件哈希见同级 `backup-manifest.json`。正式任务保持原有触发器、权限、补跑设置与时限。

如需撤回提取容量扩展，优先使用 `.artifacts/material-range-10x-20261112/rollback-config` 恢复旧限额并继续使用新版读取程序。该配置将文件材料恢复为 18,000 字符，同时保留新版对超过旧 100,000 字节上限的附件的读取与修复能力。原程序包继续保留用于隔离恢复；业务数据库、已发布文件、预览和新增调用记录持续保留。

2026-11-04 **17:47:09** 已切换至 `.releases/rust-20261104-xls-formula-01`，修复 XLS 中文公式导致的解析进程退出。当前回退包 `.releases/rust-20261101-personal-only-01` 完整保留。配置、两项任务 XML、报告库和扫描库一致备份、当前与历史冻结文件位于 `.artifacts/xls-parser-fix-20261104/deployment-01/before`，逐文件哈希见同级 [backup-manifest.json](../.artifacts/xls-parser-fix-20261104/deployment-01/backup-manifest.json)。回退时恢复配置中的两个解析程序路径及两项任务的执行动作，核对同包解析程序并执行 `doctor --strict` 与任务回读；业务数据库和切换后新增数据继续保留。正式任务手动执行、问题原文件解析及数据保持证据见[部署最终核验](../.artifacts/xls-parser-fix-20261104/deployment-01/final-verification.json)。

以下较早部署记录按发生时状态保留；2026-11-03 已清理的历史备份不再可恢复，具体范围见[当前运行状态](current-state.md)。

2026-11-01 **00:55:52** 已切换至 `.releases/rust-20261101-personal-only-01`，对应已验收包 `personal-ablation-20261101-final`。本次回退包为完整保留的 `.releases/rust-20261029-summary-1500-01`；配置、两项任务 XML、报告库与扫描库一致备份、当前与历史冻结文件位于 `.artifacts/personal-ablation-20261031/deployment-01/before`，逐文件哈希见同级 `backup-manifest.json`。两项任务仅修改执行动作和工作目录，配置仅修改 Office/PDF 路径；触发器、权限、启用状态与时限保持。回退时按 `before/settings.yaml` 和两份任务 XML 恢复对应程序路径与任务动作，核对同包解析程序并重新执行 `doctor --strict` 与任务回读。保留当前数据库及切换后新增数据，数据库备份用于核查与隔离恢复。部署与任务实跑证据见同级 [final-verification.json](../.artifacts/personal-ablation-20261031/deployment-01/final-verification.json)。

2026-10-29 11:35:36 已切换至 `.releases/rust-20261029-summary-1500-01`（个人日报正文硬上限 1,500 字）。本次回退包为完整保留的 `.releases/rust-20261028-summary-compact-01`；配置、两项任务 XML、报告库及扫描库一致备份位于 `.artifacts/personal-summary-extension-20261029/deployment-01/before`，逐文件哈希见同级 `backup-manifest.json`。本次仅更新既有任务的执行动作与工作目录，并改写配置中的两个解析程序路径，触发器、权限和启用状态保持。回退时按备份恢复对应程序路径、任务动作和配置，核对同包解析程序并重新执行 `doctor --strict` 与任务回读；当前业务数据库、报告和调用账本继续保留，禁止用旧数据库备份覆盖新增数据。部署、恢复 10 月 28 日日报及任务实跑结果见同级 [final-verification.json](../.artifacts/personal-summary-extension-20261029/deployment-01/final-verification.json)。

2026-10-28 14:31:33 已切换至 `.releases/rust-20261028-summary-compact-01`。本次回退包为完整保留的 `.releases/rust-20261027-collection-clean-01`；配置、两项任务 XML、报告库及扫描库一致备份位于 `.artifacts/personal-summary-compaction-20261028/deployment-01/before`，逐文件哈希见同级 `backup-manifest.json`。本次仅更新既有任务的执行动作和配置中的两个解析程序路径，触发器及权限保持。回退时按备份恢复对应程序路径、任务动作和配置，核对同包解析程序并重新执行 `doctor --strict` 与任务回读；当前业务数据库、报告和调用账本继续保留，禁止用旧数据库备份覆盖新增数据。部署及正式任务实跑结果见同级 [final-verification.json](../.artifacts/personal-summary-compaction-20261028/deployment-01/final-verification.json)。

2026-10-27 18:55 的残留清理版本为 `.releases/rust-20261027-collection-clean-01`。本轮回退包为保留的 `.releases/rust-20261027-collection-retired-02`；任务 XML、配置和快照位于 `.artifacts/personal-collection-residue-20261027/deployment-01/before`，该处数据库一致备份已无损归档，恢复方式见下文。源码备份及逐文件哈希见同级 `source-before.zip` 和 `source-before.json`。回退仅恢复程序路径、两项任务和配套配置，保留切换后新增的报告、调用账本和快照。最新核验见同级 `final-verification.json`。

2026-10-27 日内采集退役的恢复资料位于 `.artifacts/personal-collection-retirement-20261027`，各文件 SHA-256 见 `backup-manifest.json`。回退到上一每日扫描包时，使用保留的 `.releases/rust-20261027-daily-scan-01`，恢复 `deployment-01/before/daily-settings.yaml` 及 `daily.xml`、`health.xml`，重新核对 Worker 路径、任务触发和启用状态。回退不覆盖报告库与新增业务记录。

2026-10-27 的空间清理将 27 个静态数据库副本合并为 15 份不同内容，保存于 `.artifacts/project-space-cleanup-20261027/phase2/database-backups.zip`。原路径、大小、修改时间和 SHA-256 保存在同目录 `recovery-index.json.gz`，压缩包及索引的校验值见 `recovery-catalog.json`。恢复程序会核对内容，并拒绝覆盖已有的不同文件。运行下面的命令可把残留清理前的数据库恢复到原备份位置；需要隔离恢复时添加 `--destination <项目内目标路径>`。

```powershell
C:/ProgramData/miniforge3/python.exe .artifacts/project-space-cleanup-20261027/phase2/restore.py --path .artifacts/personal-collection-residue-20261027/deployment-01/before/reports.sqlite3
```

同一索引还保存已清理测试材料的恢复原件路径。压缩包、索引、恢复程序及这些原件需共同保留；完整说明见[恢复说明](../.artifacts/project-space-cleanup-20261027/phase2/RECOVERY.txt)。历史数据库仅用于核查与隔离恢复，正式报告库继续保留全部新增记录。

如需恢复旧日内链路，另行确认恢复范围后，先从 `cache.zip`、`collector-config.zip`、`retired-release-complete.zip` 恢复清单中的三个原路径并逐文件核验。旧任务定义位于同一 `before` 目录的 `collect.xml`、`parse.xml`；只有相应目录、匹配程序及配置均恢复完成后才能注册。`cache-ledger.json` 保存退役前登记表；如已有新扫描快照，按仍然存在的文件合并恢复，不能覆盖新增登记。旧数据库一致备份用于核查与隔离恢复。

回退前应在隔离副本验证目标程序能读取新产生的 v6 详报及大附件。保留支持 v6 的程序用于查询和原样恢复。旧 Rust 二进制可能无法读取新增 v5 报告。回退时应为旧程序使用隔离的数据目录，保留新程序对新增报告的只读访问和修复能力。新处理缓存可以到期，但报告库及其新记录必须保留；禁止用切换前的数据库备份覆盖新增记录。

旧扫描库归档命令中的 `$legacyBundle` 指向含 `archive-scanner` 的配套旧发布包根目录。脚本按自身路径找到同包程序。源码仓库的 `docs/archive/README.md` 也提供脚本原件的还原方法。

```powershell
./ai-daily-report.exe --config-dir D:/DailyReport/shared/config backup --output D:/DailyReport/shared/backups/reports-before-switch.sqlite3 | Out-Host
& (Join-Path $legacyBundle 'scripts/archive_scanner_database.ps1') -SourceDatabase <旧扫描库> -ArchiveDirectory <归档目录>
./scripts/update_release_pointer.ps1 -Mode Switch -PointerPath D:/DailyReport/current.json -ReleaseVersion <version> -ScannerDatabasePath shared/data/db/scan_index_rust_v3.sqlite3 -Apply
./scripts/update_release_pointer.ps1 -Mode Rollback -PointerPath D:/DailyReport/current.json -Apply
```

SQLite 备份使用一致快照，包含已经提交到 WAL 的数据，并验证完整性。目标必须不存在。版本指针原子替换，保留原指针备份及上一版本引用。回退切换程序及其扫描库，报告库、调用账本和新增快照继续保留，不用旧备份覆盖新业务数据。

旧 Python 拒绝新的 v3 日报结构。按 2026-10-15 已确认的回退范围，旧任务可继续后续日期的旧格式生成；新格式日报的查询、周月汇总和未完成运行恢复继续使用保留的 Rust 包，不向旧格式转换。

正式切换前保存旧源码、可运行环境、配置、快照、任务 XML 和文件哈希，核对未完成作业与正在执行的进程。真实每日窗口核对目标日、退出码、数据库与正文哈希、来源和模型用量。本轮生效范围见[当前状态](current-state.md)，更早扫描版本的清理条件保留在[历史运行记录](archive/history/runtime-through-20261027.md)。模拟任务及手动运行分别记录，不能代替真实窗口。
