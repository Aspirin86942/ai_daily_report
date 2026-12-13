# 当前运行与验收状态

## 2026-12-13　Windows 性能与恢复正式版

当前正式版为 [`rust-20261213-performance-02`](https://github.com/Aspirin86942/ai_daily_report/releases/tag/rust-20261213-performance-02)。`main` 从 `321ea94c` 快进至程序提交 `ae2df722`，包含 48 个提交。[程序提交的远端检查](https://github.com/Aspirin86942/ai_daily_report/actions/runs/49058801915)通过。大历史库查询、文件准入、Office 提取和中断恢复的对照结果见[性能与可靠性复核](architecture/performance-20261213.md)。

- **部署**　上海时间 11:07 完成日报与健康任务切换。两项任务均已启用，执行程序和工作目录已与新版核对。触发时间、任务权限、配置目录与数据位置保持不变。下次健康任务为 12 月 13 日 23:00，下次日报任务为 12 月 14 日 09:00。
- **运行状态**　严格自检通过。12 月 12 日的日报及附件核验一致，扫描索引、缓存和磁盘检查正常。历史缺报和未决调用告警在切换前已经存在，健康检查仍为 `unhealthy`。部署未触发补报、计划任务或外部模型请求。
- **回退**　回退目标为 `rust-20261213-governance-02`。切换前已备份任务定义、权限与报告库。前后两次回退预演一致，发布指针、调用台账、待恢复材料及报告库校验值未变。发布与回退记录保存在本机 `.artifacts/arch-deentropy-release-perf-20261213/`。
- **发行验证**　修正了 Windows 使用不同目录别名时对已删除材料的排除判断。Rust 工作区 712 项通过，另跑 9 项专项。Windows 任务替身 260 项和发布包检查 12 项均通过。合成材料的 9 项事实全部进入附件，8 项进入正文。PDF 协议 v1，图片识字保持关闭。
- **下载校验**　Windows x64 压缩包共 342 个文件，已从 GitHub 下载并逐一对照部署目录。压缩包 SHA-256 为 `8f989f32b072d6078cc8af4700c34c07b33b0ea8cf41a624b7b81bd7fcdc3fe1`。
- **归档**　本机 `.artifacts/arch-deentropy-perf-20261213/` 已保存 65,870 个验收文件，双端哈希核验一致。16 个合成测试链接另存映射。已移除本轮隔离工作树，保留旧发行包、回滚资料和主工作树。

## 2026-12-13　Windows 正式版与三项架构决议

本次切换时使用 [`rust-20261213-governance-02`](https://github.com/Aspirin86942/ai_daily_report/releases/tag/rust-20261213-governance-02)，现保留作回退版本。`main` 从 `d81cdaf8` 快进至 `89f7490c`，包含隔离分支的 25 个提交。[该提交的远端检查](https://github.com/Aspirin86942/ai_daily_report/actions/runs/48998031532)通过。按真实格式核对 Office 文件准入、按模型步骤预留磁盘与台账空间、按模块跟踪复杂度的规则见[决策记录](architecture/deentropy-adr.md)。

- **部署与回滚**　上海时间 00:40 完成日报与健康任务切换。两项任务均已启用，动作与正式包一致。触发时间、权限、配置目录与静态任务定义保持不变。回退目标为 `rust-20261206-governance-decisions-02`，切换前后两次回滚预演返回相同的原始动作。备份、哈希及回读证据存于本机 `.artifacts/arch-deentropy-deployment-20261213/`。
- **运行状态**　正式配置严格自检通过，切换未发起模型请求。发布指针、调用台账、冻结材料和报告库与切换前一致。业务健康检查仍有切换前已存在的缺报及历史调用告警，未触发补报。使用数据库副本和合成输入做本地演练，新旧程序都能完成写入。实际调度结果由日常日志记录。
- **发行校验**　Windows x64 压缩包包含 341 个清单内文件及 `manifest.json`。发布前重新映射编译机路径，用通用说明替代本机运维记录，并将部署路径改为示例。配套程序通过三项独立验收、12 项发布包检查和 9 项合成事实验证。下载回读的压缩包 SHA-256 为 `ae8703e6ca117b9269c9558b94653487e8999c22c7a867906401f40c7f32d64a`。PDF 协议 v1，图片识字保持关闭。
- **证据与工作树**　`arch-deentropy-20261212` 与 `arch-deentropy-decisions-20261212` 两个验收目录已完整转存至主工作树的 `.artifacts/`，4,765 个文件逐一核对大小及哈希。已移除隔离工作树，保留旧程序、回滚包和历史证据。

上次切换的观察窗口已结案。`.artifacts/arch-deentropy-decisions-deployment-20261206-1223/` 内的 `window-health-20261206T231534221758.json` 记录 12 月 6 日 23:00 的既有内容告警。`window-daily-20261207T091008753954.json` 记录 12 月 7 日 09:00 的日报发布通过。`follow-up-completed-20261207T091205530477.json` 确认观察任务已删除，未执行回滚。

## 四轮架构降熵与四项决议合并、正式包部署与工程验收（2026-12-06，上海时间）

- **主干合并与分支清理**：隔离分支 `codex/arch-20261206`（`99114f89..0bb8aefc`，21 个提交，涵盖四轮架构降熵与 `ADR-026` 至 `ADR-039` 四项决议）已无冲突快进合并回本地 `main`（`0bb8aefcd787ccc432e5d05c938be9eb4f6dfd15`）。工作树中的离线验收目录 `.artifacts/arch-deentropy-20261206/`（含 `module-dependencies.jsonl` `30,661` 字节）与 `.artifacts/arch-deentropy-decisions-20261206/` 已迁入主工作树 `.artifacts/` 并核对 `acceptance.json` SHA-256（`54d1a20da9f61459d82c51399367cb64bcd4cc1511b69053a95df418d0883459`）及全部 `39` 份证据文件哈希一致；外置工作树 `C:\Users\lcf\.codex\worktrees\arch-20261206\ai_daily_report`（含空父目录 `C:\Users\lcf\.codex\worktrees\arch-20261206`）与已合并本地分支 `codex/arch-20261206` 已清理。
- **全量工程验收**：在本地 `main`（`0bb8aefc`）上独立执行全量门禁全部通过：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo check -p pdf_worker --features ocr --all-targets --locked`、`cargo build --workspace --locked --bins --examples`、`cargo test --workspace --locked --no-fail-fast`（`456 passed, 0 failed, 8 ignored`）、`cargo test --workspace --examples --locked`（`2 passed, 0 failed`）、`architecture_contracts`（`26 passed, 0 failed`，4 编译入口 156 节点 0 环，生产源码 `31,793` 行 / `134` 文件 <= `31,800` 行限额，`13` 份 PowerShell 脚本纯 ASCII 无 BOM）；6 项适用离线 `ignored` 专项全部通过（跳过需外部 OCR 权重的推断测试及发行计时基准，运行时 OCR 保持关闭）：`scan::tests::real_pdf_reservations_refill_in_order_and_reuse_page_observations`、`v2_frozen_replay`（3 份历史合成输入逐字节一致）、`retained_scanner_archive_includes_wal_and_preserves_original` 与 `accept_windows_bundle.ps1`（`3/3` 独立正式包验收通过，`remote_model_calls=0`、`production_tasks_changed=0`）；Python 4 组标准库回归 `117` 项运行（`116` 通过、`1` 项 Windows 按平台跳过 POSIX 特殊文件，`0` 失败）、`verify_rich_facts.py --require`（`9/9` 解析/冻结/送入请求/附件、`8` 项正文、`9/9` 附件原文定位、`remote_requests=0`）、Windows PowerShell 5.1 6 套隔离回归（`windows_operations` `58`、`windows_health_notify` `133`、`windows_daily_scan` `6`、`personal_operations` `7`、`windows_kernel_rollback` `10`、`windows_release` 篡改校验 `8/8`，实际计划任务变更 `0`），以及 `docs/archive/development-assets-20261206/assets.zip`（SHA256 `b056476698741b5899f25187e16d7a6b7de1d2eb4d9c597c235da9b41e791845`）按文档还原并逐文件核对 `26` 项 / `103,841` 字节哈希一致。
- **当前生效版本**：基于干净提交 `0bb8aefcd787ccc432e5d05c938be9eb4f6dfd15`（`source_dirty=false`）构建并验证 `.releases/rust-20261206-governance-decisions-02`（清单内 `341` 个文件 / `23,595,121` 字节，含 `manifest.json` `89,059` 字节共 `342` 个文件 / `23,684,180` 字节，`engine_build`: `64c45106e40ef41985cf30d0c336217bb2c252f8130ede8c147636ee0ced24ac`，`parser_content_identity`: `2cde8e8b809834bb21e968fe9e2cb262974dee8435e94df735ed937f66835b7a`，`ai-daily-report.exe` SHA256: `b87ab54a974d82ee218321fb79dbd43ecf2409ac3cf1d68e3909019313912f7b`，`ai-daily-pdf-worker.exe` SHA256: `ec32fa07e3817ce53080923087333149d375bf9709f85dff0497552b46dfcf44`，PDFium: `79d4676b656cfb1abcea88f9ade3b4b0826c5200382db5f4ec72a636c598c118`，manifest SHA256: `ce1c83423401c4714c259eaa5ec54352bd535be4b008e7964b2d98af116a59f5`）。`verify_windows_release.ps1` 返回 `verified`，`accept_windows_bundle.ps1`（`3/3`）与 `tests/windows_release.ps1`（`8/8`）通过，针对 `config-rust` 的只读 `doctor --strict` 退出码 `0`（`status=ok`、`database=ok`、`templates=3`、`scanner.status=ok`、`model.calls=0`）。
- **备份、回滚、即时验收与待观察自然窗口**：切换前备份与回滚材料位于 `.artifacts/arch-deentropy-decisions-deployment-20261206-1223/`，包含一致备份 `before/reports.sqlite3`（`1,032,876,032` 字节，SHA256 `e655c05208bb8ff57db4d894ca251428af674d9509aa756623c950fb2e6a3bd3`，`quick_check=ok`）与回滚清单 `rollback/task-rollback.json`（SHA256 `a12e80b1e5f1beac3b88c2f29486fc0f6acc5507fe4f60a094f57beff2c4c2f3`，`target_sha256` `e661982ad926f2e8c2498563466511ce21299e323e44eafd97bf103f3778ef31`，回退目标 `.releases/rust-20261205-arch-deentropy-r3-01`）。`2026-12-06 12:38:33 +08:00` 原位切换 `AI Daily Report` 与 `AI Daily Report Health` 至 `.releases/rust-20261206-governance-decisions-02`，`check_daily_task.ps1` 回读均为 `MatchesPlan=true`、`Differences=[]`、`CredentialVisibleInInspector=true`，且 `kernel_task_rollback.ps1 -Restore` 预演返回 `0`。`2026-12-06 12:38:54 +08:00` 即时验收触发 `AI Daily Report` 返回 `0`（`logs/personal/scheduled-2026-12-06.jsonl` 记录 `target_date=2026-12-05`、`action=existing`、`run_id=b15f7acb6946cece112a982860cc85be`、`model_calls=0`、`duration_ms=1294`，正文与附件哈希匹配；`health_notify.ps1` 退出码 `1`、`verdict=warning`、`anomalies=[]`，仅保留 `REPORT_CONTENT_PARTIAL`；8 MiB 控制池按既有规则压缩 `2` 条旧调用明细，永久日期计数与 `236` 日发布指针不变）。本次只读复核 `health --format json` 返回预期 `warning`（退出码 `1`）：`REPORT_NOT_PUBLISHED=ok`、`RUN_ATTENTION=ok`（`active=0`、`pending=0`、`recent_failures=0`）、`HISTORICAL_REPORT_ATTENTION=ok`、`SCAN_INDEX_INTEGRITY=ok`、`DISK_SPACE=ok`（`382.7 GiB`）、`PROCESSING_CACHE=ok`（`146,746,216` 字节），仅保留 `2026-12-05` 的 `REPORT_CONTENT_PARTIAL`（`PARSE_BOUNDED`、`MODEL_COMPACTION_TOO_LONG`、`PERSONAL_OUTPUT_REDUCED`）。两项待观察首个自然窗口为 `2026-12-06 23:00` Health 与 `2026-12-07 09:00` Daily。
- **旧版与远端边界**：`.releases/rust-20261205-arch-deentropy-r3-01` 及更早正式发布包、回滚材料与归档继续保留；本轮未执行远端推送或旧包删除。

## 三轮架构降熵合并、新正式包部署与任务切换（2026-12-05，上海时间）

- **主干合并与全量门禁**：隔离治理分支 `Aspirin86942/arch-deentropy-20261205`（8 个原子提交：`328f7f7e`、`f6836adb`、`9af319d4`、`13f8d08f`、`8d6c983a`、`f004a545`、`91aa3bfc`、`fda6fea1`）已无冲突快进合并回本地 `main`（`8e1ae9cc..fda6fea1`）。本轮完成个人存储与保留边界收口、`model/` 与 `run/personal/` 规划/执行/渲染解耦、跨三包解析审计与路由统一、切断 `reports -> scan` 与 `publish -> processing_cache`、全工作区 4 编译入口 156 节点子模块零环消除、Windows 发布/历史维护脚本收敛，以及 `architecture_contracts` 23 项 AST/SSOT/跨工具链同步门禁（生产源码 `31,780` 行 / `134` 文件，上限收紧至 `31,800` 行）与 `.github/workflows/rust-gates.yml` 补全。合并前全量独立验证通过：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo check -p pdf_worker --features ocr --all-targets --locked`、`cargo build --workspace --locked --bins --examples`、`cargo test --workspace --locked`（`433 passed, 0 failed, 8 ignored`）、`--examples`（`2/2`）、`v2_frozen_replay -- --ignored`（3 份历史包逐字节一致）、Python 4 组标准库回归（`109/109`）、`verify_rich_facts.py --require`（`9/9` 原文定位，`remote_requests=0`）与 5 套 Windows PowerShell 5.1 隔离套件（`202/202`，实际任务变更 `0`）。
- **当前生效版本**：已基于干净提交 `fda6fea18ee601cc1fffb17d2407412d9bb72d13`（`source_dirty=false`）构建并验证 `.releases/rust-20261205-arch-deentropy-r3-01`（清单内 `341` 个文件 / `23,584,720` 字节，含 `manifest.json` `89,055` 字节共 `342` 个文件 / `23,673,775` 字节，`engine_build`: `ad6f211746c520c567822d0ae27447beca475800bfcc3509ac103fe7d409bdcf`，`parser_content_identity`: `9b32a7cdc45d22e8444ceed85f106d7354271514e2651b37a988695d0973a672`，`ai-daily-report.exe` SHA256: `ccd7928c3378a274d97a558f2c86fae2978b96b98a602ea47682f39a38e617b5`，`ai-daily-pdf-worker.exe` SHA256: `62286278d6e1d3b3176005b32c1117a1ede324330df1f1d1a964e48a4ef7607b`，PDFium: `79d4676b656cfb1abcea88f9ade3b4b0826c5200382db5f4ec72a636c598c118`，manifest SHA256: `56545478221d5d02ec46ce0916461880ccc3418a3d59f991371263722d87f458`）。`verify_windows_release.ps1` 返回 `verified`，3 项独立包验收收据位于 `.releases/rust-20261205-arch-deentropy-r3-01-acceptance-16b7eebbdc0c4720988d4d84179cf1b0/acceptance.json`，`tests/windows_release.ps1` 篡改校验 `8/8` 通过，新包针对 `config-rust` 的 `doctor --strict` 退出码 `0`（`status=ok`、`database=ok`、`templates=3`、`scanner.status=ok`、`model.calls=0`）。
- **备份、回滚与任务切换**：切换前已完成在线一致性备份 `.artifacts/arch-deentropy-r3-deployment-20261205/before/reports.sqlite3`（`1,034,428,416` 字节，SHA256 `e83a0c8bc7e6de46d787d6f8685db0063095138df8de33092e0b8ec6267bcd9b`，`PRAGMA quick_check=ok`）与回滚清单 `.artifacts/arch-deentropy-r3-deployment-20261205/rollback/task-rollback.json`（SHA256 `39c4aeb61d569062c83ef43b6a4e1347fa202e4e592cb92456b1ea5cb59645bb`，`target_sha256` `e661982ad926f2e8c2498563466511ce21299e323e44eafd97bf103f3778ef31`，回退目标 `.releases/rust-20261204-ops-hardening-01`）。持有任务维护互斥锁与 `rollback-guard` OS 锁原位切换 `AI Daily Report` 与 `AI Daily Report Health` 至 `.releases/rust-20261205-arch-deentropy-r3-01`（`config-rust` 配置未修改），`check_daily_task.ps1` 回读均为 `MatchesPlan=true`、`Differences=[]`、`CredentialVisibleInInspector=true`，且 `kernel_task_rollback.ps1 -Restore` 预览返回 `0`。
- **实机运行、健康检查与索引验证**：`2026-12-05 19:06:50 +08:00` 经任务计划程序实机触发 `AI Daily Report` 返回 `0`（`logs/personal/scheduled-2026-12-05.jsonl` 记录 `action=existing`、`target_date=2026-12-04`、`run_id=0cfd26f51fc8c7f6fb719c9314e747fd`、`quality=partial`、`model_calls=0`、`duration_ms=2130`；下次触发 `2026-12-06 09:00:00`）。随后运行新版 `health_notify.ps1 -NoNotify` 返回预期 `warning`（退出码 `1`，`execution_status=succeeded`、`duration_ms=13869`、`anomalies=[]`、`tasks=2`、`notified=false`）：`REPORT_NOT_PUBLISHED=ok`、`RUN_ATTENTION=ok`（`active=0`、`pending=0`、`recent_failures=0`）、`HISTORICAL_REPORT_ATTENTION=ok`（无异常）、`SCAN_INDEX_INTEGRITY=ok`、`DISK_SPACE=ok`（`388.5 GiB`）、`PROCESSING_CACHE=ok`（`195,496,274` 字节），仅保留 `2026-12-04` 正常部分内容限定提示 `REPORT_CONTENT_PARTIAL`。只读运行 `search --query 2026-12-04 --format json` 返回 `0`（`index_rebuilt=true`、`source_rows_read=239`、`total=1862`，`data/db/report_search.sqlite3` `index_meta` `schema_version='7'`、`indexed_fragments=33619`、`skipped_reports=66`）。
- **旧版发布包保留**：`.releases/rust-20261204-ops-hardening-01` 及更早正式发布包与回滚材料完整保留；本轮未执行远端推送或旧包删除。

## 历史与日常运维加固、公司网关切换及新正式包部署（2026-12-04，上海时间）

- **Stage 1：网关切换与缺失日报补发**：由于原默认网关 Magpie（`openai/gpt-6.1-terra`）配额耗尽返回 HTTP 429，已通过 `scripts/set_model_service.ps1 -Service company -Apply -CheckModel` 将 `config-rust` 活跃模型服务切换至公司网关 `company`（`deepseek` / `deepseek-v4-flash`，`model_verified=true`、`model_calls=1`，配置备份保存于 `data/model_config_backups/settings-ab7728a0393b4c35bf0ea9ff3c1991b0.json`），并调用正式包 `.releases/rust-20261129-governance-v2-01` 完成 `2026-11-30`、`2026-12-02`、`2026-12-03` 共 3 日缺失日报的 `--regenerate --reason` 补发（共 `7` 次真实模型调用：自检 `1` 次 + 补发各 `2` 次；`2026-11-30` `run_id=775148a627e093662f5423660354a294`、`2,644` 字节摘要 / `799,369` 字节附件、`4` 项；`2026-12-02` `run_id=9af1db6c8011e941c3e6d9aae0b21a49`、`2,523` 字节摘要 / `138,462` 字节附件、`3` 项；`2026-12-03` `run_id=80505e8cb7a897cc027cc9ec9a12ec09`、`1,847` 字节摘要 / `584,593` 字节附件、`3` 项，均以 `quality=partial` 发布并落库完整依据与附件）；按决策保留 `2026-12-01`、`2026-11-24`、`2026-11-27` 原有状态不重跑。
- **Stage 2：5 项根因修复与全量门禁**：已在 `main`（`75d4cfd0` 与 `379ef0c7`）完成代码加固并更新 `.gitignore`：(1) `compact_personal_until` 保护 7 日内仍有本地快照且未失效的 `Prepared|Generating` 未发布运行免于被 8 MiB 控制池诊断清理淘汰，并将未传 `--check-model` 的 `doctor --strict` 改为只读 `App::open_history`；(2) 在 `model/mod.rs` 新增请求失败分类（`MODEL_QUOTA_EXHAUSTED`、`MODEL_AUTH_FAILED`、`MODEL_HTTP_ERROR`）与 <=160 字符脱敏摘要；(3) 将有界 `.xlsx` 体积上限由 `50 MiB` 放宽至 `200 MiB`（`200 * 1024 * 1024`，配置仍为默认 50 MiB 时在 `RustXlsxBoundedV2` 自动提升），并在 `personal_recovery.rs` 中将 `FILE_SIZE_LIMIT` 与 `MODEL_COMPACTION_TOO_LONG`（仍保留于 `report.gaps` 与 `REPORT_CONTENT_PARTIAL`）移出永久 `HISTORICAL_REPORT_ATTENTION`；(4) `personal_recovery::issues` 改用流式 `serde_json::from_str::<RecoveryReport>` 且 `run_attention_counts` 增加 24 小时前 2 日 SQL 下界，避免 `health` 全表扫描历史大 JSON；(5) `processing_cache::prune_snapshots` 仅删除 `snapshots/` 下已清空的直接子目录。全量门禁通过：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo build --workspace --locked --bins --examples`、`cargo test --workspace --locked`（`39` 组测试合计 `407 passed, 0 failed, 8 ignored`）、`architecture_contracts`（`14 passed; 0 failed`，生产源码 `31365` 行 / 限额 `31906` 行）、Python 4 组测试（`106` 项 `OK`）、`scripts/verify_rich_facts.py --bundle rust/target/debug --require`（`remote_requests=0`）、`tests/windows_health_notify.ps1`（`133` 项通过）与 `tests/windows_operations.ps1`（`37` 项通过）。
- **当前生效版本**：已基于干净提交 `379ef0c784aa8a320b7079521cc469a45cbebc5b`（`source_dirty=false`）构建并验证 `.releases/rust-20261204-ops-hardening-01`（清单内 `341` 个文件 / `23,640,505` 字节，含 `manifest.json` `62,064` 字节共 `342` 个文件 / `23,702,569` 字节，`engine_build`: `bb3cab65740a44071f864401aa88a994525541e933836b23b63631522aaaaeff`，`parser_content_identity`: `b25752de61fbe968f87893372a327355ca7dabdd92a048a80352bc6f05090c69`，`ai-daily-report.exe` SHA256: `39fc1f7b632412fdf43bd998fb653c134ba06356ad46c900595dc9dff4c36bc6`，`ai-daily-pdf-worker.exe` SHA256: `3fd8cd33e44c85e0965712dbb8b93a328459f665dda6809422cf78f11f64a8ce`，PDFium: `79d4676b656cfb1abcea88f9ade3b4b0826c5200382db5f4ec72a636c598c118`，manifest SHA256: `f18ef269fe04e3c9fa0ef1aab9e74429db18c77c8599a0bd5725b54c93d388b0`）。`verify_windows_release.ps1` 返回 `verified`（验收收据 `.releases/rust-20261204-ops-hardening-01-acceptance-57524f98f8144b69890d82fc518d59e5/acceptance.json`），新包 `doctor --strict` 退出码 `0`（`status=ok`、`database=ok`、`templates=3`、`scanner.status=ok`、`model.calls=0`）。
- **备份、回滚与任务切换**：切换前已完成在线一致性备份 `.artifacts/ops-hardening-deployment-20261204/before/reports.sqlite3`（`1,018,376,192` 字节，SHA256 `b033ed5feeb1216b315f9ee2fd1e41762fa939eaac9a66a06d3fc42f7d345eaa`，`PRAGMA quick_check=ok`）与回滚清单 `.artifacts/ops-hardening-deployment-20261204/rollback/task-rollback.json`（SHA256 `9106fe34a59aaf19c9df2a9a92d412245989853f385f6130c3b834bfcb2b04dd`，`target_sha256` `e661982ad926f2e8c2498563466511ce21299e323e44eafd97bf103f3778ef31`，回退目标 `.releases/rust-20261129-governance-v2-01`）。`AI Daily Report` 与 `AI Daily Report Health` 两项正式任务已原位切换至 `.releases/rust-20261204-ops-hardening-01`，`check_daily_task.ps1` 回读均为 `MatchesPlan=true`、`Differences=[]`、`CredentialVisibleInInspector=true`，且 `kernel_task_rollback.ps1 -Restore` 预览返回 `0`。
- **实机运行、健康检查与索引验证**：已清理 `data/daily_cache/snapshots/` 下 `72` 个历史遗留空目录（保留 `14` 个活跃目录）。`2026-12-04 12:01:07 +08:00` 实机触发 `AI Daily Report` 返回 `0`（`logs/personal/scheduled-2026-12-04.jsonl` 记录 `action=existing`、`target_date=2026-12-03`、`run_id=80505e8cb7a897cc027cc9ec9a12ec09`、`quality=partial`、`model_calls=0`、`duration_ms=901`）。随后运行 `health_notify.ps1 -NoNotify` 返回预期 `warning`（退出码 `1`，`execution_status=succeeded`、`duration_ms=10584`、`anomalies=[]`）：`REPORT_NOT_PUBLISHED=ok`、`RUN_ATTENTION=ok`（`active=0`、`pending=0`、`recent_failures=0`）、`HISTORICAL_REPORT_ATTENTION=ok`（`reports=[]`）、`SCAN_INDEX_INTEGRITY=ok`、`DISK_SPACE=ok`（`390.1 GiB`）、`PROCESSING_CACHE=ok`（`169,443,782` 字节）、`AI Daily Report` `last_result=0`，仅因当前 `2026-12-03` 报告存在正常的 `EXCERPT_BOUNDED`/`PARSE_BOUNDED`/`MODEL_COMPACTION_TOO_LONG`/`PERSONAL_OUTPUT_REDUCED`/`REQUEST_MATERIAL_BOUNDED` 报告内容限定提示而处于 `REPORT_CONTENT_PARTIAL=warning`。只读运行 `search --query 2026-12-03 --format json` 返回 `0`（`index_rebuilt=true`、`source_rows_read=238`、`total=1`，`data/db/report_search.sqlite3` `index_meta` `schema_version='7'`、`indexed_fragments=30560`、`skipped_reports=66`）。
- **旧版发布包保留**：`.releases/rust-20261129-governance-v2-01` 及更早正式发布包与回滚材料继续保留。

## 二轮架构治理待确认收口与新正式包部署（2026-11-29，上海时间）

- **待确认收口与全量门禁**：已完成 4 项待确认治理与兼容收口并在 `main`（`1546d3fc`）落库：(1) 倒序来源范围合并不再丢失不交叠区间，继续保留两套附件版式历史字节（`ADR-015`）；(2) `&#13;` 回车实体在搜索文本提取阶段解码且保留字面 `&amp;#13;`，`report_search` 索引版本升至 `7` 并自动重建旧 v6 索引（`ADR-016`）；(3) 计划任务在业务/健康主结果之后写入计划日志失败时以退出码 `3` 显式区分，`health_notify.ps1` 同步映射为 `HEALTH_PROGRAM_FAILED`（脚本退出码 `4`）且不掩盖 `daily --scheduled` 自身业务失败（`ADR-017`）；(4) `deduplicate_historical_artifacts.py` 复用 `compress_historical_artifacts.py` 的计划任务窗口查询并在每次写前/回滚前复检截止窗口，同时修复 `RenameInfo.name` UTF-16LE NUL 终止预留缺陷并适配测试对空 Win32 桌面 `EnumWindows == 0`（`GetLastError == 0`）的判定（`ADR-018`）。全量门禁通过：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo build --workspace --locked --bins --examples`、`cargo test --workspace --locked`（`400 passed, 0 failed, 8 ignored`）、Python 4 组测试（`test_parser_content_identity.py`、`test_rich_facts.py`、`test_historical_artifact_compression.py`、`test_historical_artifact_deduplication.py` 共 `106` 项 `OK`）与 `tests/windows_health_notify.ps1`（`133` 项通过）。
- **当前生效版本**：已基于干净提交 `1546d3fcecf72d636be6c4f41348eef9767efdcf`（`source_dirty=false`）构建并验证 `.releases/rust-20261129-governance-v2-01`（清单内 `341` 个文件 / `23,595,083` 字节，含 `manifest.json` 共 `342` 个文件 / `23,657,147` 字节，`engine_build`: `d2999706afd035c53320affd6cef389f67224e7de3918e7680c032a9986b19e4`，`parser_content_identity`: `138dd8a356da11307eb76d97ce59d85458cf08f09ca356c53ebcc5ef508fcde6`，`ai-daily-report.exe` SHA256: `5eb06ed97a5473a0e47273a423bbbb6a00a664bcf29fd31e4dcde60bf6c1e670`，`ai-daily-pdf-worker.exe` SHA256: `7a1bc2ca48b3eb3e3e717f349253d34579a2cc37f10ff901e3e96ce5ed7d8c98`，PDFium: `79d4676b656cfb1abcea88f9ade3b4b0826c5200382db5f4ec72a636c598c118`，manifest SHA256: `02fbdbca47d77981ae45ec3d670965e52916f7d794bb81831dc92dcbc5d9c025`）。`verify_windows_release.ps1` 返回 `verified`，`doctor --strict` 退出码 `0`（`status=ok`、`database=ok`、`templates=3`、`scanner.status=ok`、`model.calls=0`）。
- **备份、回滚与任务切换**：切换前已完成在线一致性备份 `.artifacts/governance-v2-deployment-20261129/before/reports.sqlite3`（`1,088,876,544` 字节，SHA256 `e655d633da34d02383a4f6d300635a7364104ce870dcd0394f7d1b6640aba1ca`，`PRAGMA quick_check=ok`）与回滚清单 `.artifacts/governance-v2-deployment-20261129/rollback/task-rollback.json`（`target_sha256` `e661982ad926f2e8c2498563466511ce21299e323e44eafd97bf103f3778ef31`，回退目标 `.releases/rust-20261129-arch-deentropy-01`）。`AI Daily Report` 与 `AI Daily Report Health` 两项正式任务已原位切换至 `.releases/rust-20261129-governance-v2-01`，`check_daily_task.ps1` 回读均为 `MatchesPlan=true`、`Differences=[]`。
- **实机运行与检索索引升级**：`2026-11-29 14:18:07 +08:00` 实机触发 `AI Daily Report` 返回 `0`（`logs/personal/scheduled-2026-11-29.jsonl` 记录 `action=existing`、`target_date=2026-11-28`、`run_id=aa94c542c800691c6c3fe4282d6f9f9d`、`quality=no_changes`、`model_calls=0`、`duration_ms=1195`）。随后 `health_notify.ps1 -NoNotify` 与 `health --format json` 均返回 `warning`（退出码 `1`，`execution_status=succeeded`）：`REPORT_NOT_PUBLISHED=ok`、`RUN_ATTENTION=ok`、`SCAN_INDEX_INTEGRITY=ok`、`DISK_SPACE=ok`（`378.0 GiB`）、`PROCESSING_CACHE=ok`（`199,219,710` 字节）；既有 `2026-11-24`、`2026-11-27` 的 `HISTORICAL_REPORT_ATTENTION`（`FILE_SIZE_LIMIT`，缺总结为 `0`）保留。只读运行 `search --query 2026-11-17 --format json` 返回 `0`（`index_rebuilt=true`、`source_rows_read=233`、`total=10`），`data/db/report_search.sqlite3` `index_meta` 已更新为 `schema_version='7'`（`indexed_fragments=23797`、`skipped_reports=66`）。
- **旧版发布包保留**：`.releases/rust-20261129-arch-deentropy-01` 及更早正式发布包与回滚材料继续保留。

## 架构降熵合并、新正式包部署与历史基准归档（2026-11-29，上海时间）

- **主干合并与门禁**：`refactor/arch-deentropy-20261129` 已无冲突快进合并回 `main`（`c90302d0`），临时 worktree 与分支已清理。`main` 全量验证通过：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo test --workspace --locked`（`377 passed, 0 failed, 8 ignored`），以及 Python 验证脚本 `test_parser_content_identity.py`（`5` 项）、`test_historical_artifact_compression.py`（`78` 项）、`test_historical_artifact_deduplication.py`（`19` 项）全绿。
- **当前生效版本**：已基于干净提交 `037313ca`（`source_dirty=false`）构建并验证 `.releases/rust-20261129-arch-deentropy-01`（`341` 个文件 / `23,551,462` 字节，`engine_build`: `ca75395895b31d6988e916283f07a0166f3e1abcf0ecc3a5f75b4a7372ca2668`，`parser_content_identity`: `5602f1748f11ce8012f317576c56dd707937ac23358a633be84d097091a2505d`，`ai-daily-pdf-worker.exe` SHA256: `3d2f20aa07be317de3406e684cea23b69448e9cb24bb93a890dd70694575728d`，PDFium: `79d4676b656cfb1abcea88f9ade3b4b0826c5200382db5f4ec72a636c598c118`，manifest SHA256: `b3901383f4878ab1727d1cccac4728fd43c407f2b6eaa4a064da1467ce60ad78`，`ai-daily-report.exe` SHA256: `8c0174f73ad9bb33d9826bf8a639315da6b01a7f27579d6d87a37199ede4c518`）。`verify_windows_release.ps1` 返回 `verified`，`doctor --strict` 退出码 `0`（`status=ok`、`database=ok`、`templates=3`、`model.calls=0`）。
- **备份、回滚与任务切换**：切换前已完成一致性备份 `.artifacts/arch-deentropy-deployment-20261129/before/reports.sqlite3`（`1,088,876,544` 字节，SHA256 `5b277f72311e961fcffefc2094e96e6c0317f850c19fc57fb2a23fae47bbe182`，`PRAGMA quick_check=ok`）与回滚清单 `.artifacts/arch-deentropy-deployment-20261129/rollback/task-rollback.json`（`target_sha256` `e661982ad926f2e8c2498563466511ce21299e323e44eafd97bf103f3778ef31`，回退目标 `.releases/rust-20261129-attachment-dedup-01`）。两项正式任务已原位切换至 `.releases/rust-20261129-arch-deentropy-01`，`check_daily_task.ps1` 回读 `MatchesPlan=true`、`Differences=[]`。
- **实机运行核验**：`2026-11-29 02:07:24 +08:00` 触发 `AI Daily Report` 返回 `0`（`logs/personal/scheduled-2026-11-29.jsonl` 记录 `action=existing`、`target_date=2026-11-27`、`model_calls=0`、`duration_ms=1189`）。随后 `health_notify.ps1 -NoNotify` 与 `health --format json` 均返回 `warning`（退出码 `1`，`execution_status=succeeded`）：`REPORT_NOT_PUBLISHED=ok`、`RUN_ATTENTION=ok`、`SCAN_INDEX_INTEGRITY=ok`、`DISK_SPACE=ok`（`388.0 GiB`）、`PROCESSING_CACHE=ok`（`199,218,238` 字节）；既有 `FILE_SIZE_LIMIT` 与有界材料范围提示保持。
- **历史脚本归档与旧版保留**：`scripts/pdf_benchmark/`（9 个文件）已逐文件核验并归档至 `.artifacts/pdf-benchmark-retirement-20261129/pdf-benchmark-scripts.zip`（SHA256 `ef0cd7a7b99918281455ef73f7ef795df123e800df371c59e6db1b54c8f84384`）后从工作树移除；`.releases/rust-20261129-attachment-dedup-01` 及更早发布包继续保留。

## 依据附件去重压缩修复与 2026-11-25/26/27 日报恢复（2026-11-29，上海时间）

- **问题根因与代码修复**：`prepare_bounded_attachment` 此前对 v7 每日附件禁用共享标题块去重（`complete=true`）、未合并 `SourceRange` 区间且逐行展开未合并的 `omitted_ranges`，导致 `2026-11-25`、`2026-11-26`、`2026-11-27` 三日依据附件渲染体积超过 `1,000,000` 字节上限并在模型调用前失败（`PERSONAL_REPORT_TOO_LARGE`）。已通过 `MaterialMode::Bounded { dedup_shared }` + `[查看相同原文](#anchor)` 模板引用（`templates/daily_render_template.md`）+ `compact_ranges_label` + 连续/重叠 `omitted_ranges` 合并及 `search/attachment.rs` 检索兼容修复，全量 Rust 门禁（`cargo fmt --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo test --workspace --locked` `367 passed, 0 failed, 8 ignored`）通过。
- **当前生效版本**：已构建并验证 `.releases/rust-20261129-attachment-dedup-01`（`341` 个文件 / `23,526,980` 字节，`engine_build`: `ba228d6d7eae8196bf17cd5e4287a8a7ad7697dc8d838fd1ef3b55ed4464eddd`，`parser_content_identity`: `d77f6fbe78cf40ae5386ff5ce8c910b87b9aa9b06f0ebb4adb7e06270884bf98`，`pdf_worker`: `4df3fba29710ab2e4c8f6d8c717d946216fb778bdec02bff097340f54f535dbc`，PDFium: `79d4676b656cfb1abcea88f9ade3b4b0826c5200382db5f4ec72a636c598c118`，manifest SHA256: `5c2f49fd5bd23c5ba75fa11f082b7b284534738a72b5a3b06de7415dbd837050`，exe SHA256: `51fb5c076bd6ece09a02a804d43b4995161aca6149395bb491ebbb50ba818473`）。`verify_windows_release.ps1` 返回 `verified`，`doctor --strict` 退出码 `0`（`status=ok`、`database=ok`、`templates=3`、`model.calls=0`）。
- **备份、回滚与计划任务切换**：已通过新版备份 `.artifacts/attachment-dedup-deployment-20261129/before/reports.sqlite3`（`969,928,704` 字节，SHA256 `ce65cbec3e7e4a14e01b1973c6b8678c58ed82f5ae46f7be45ee4be70378ec72`）并留存回滚清单 `.artifacts/attachment-dedup-deployment-20261129/rollback/task-rollback.json`（`target_sha256` `e661982ad926f2e8c2498563466511ce21299e323e44eafd97bf103f3778ef31`）。已原地切换 `AI Daily Report` 与 `AI Daily Report Health` 计划任务至 `.releases/rust-20261129-attachment-dedup-01`，`check_daily_task.ps1` 校验两项均 `MatchesPlan=true`、`Differences=[]`。
- **缺失工作日补发验收**：
  - `2026-11-25`（`--regenerate`）：run `90b17c241d10eae6dadde54ef8f4c64d`，`action=published`、`model_calls=1`、`quality=partial`，日报 `2,353` 字节，完整依据附件 `695,121` 字节。
  - `2026-11-26`（`--regenerate`）：run `a8099d45c8007c0b62a7af4891d84487`，`action=published`、`model_calls=1`、`quality=partial`，日报 `2,314` 字节，完整依据附件 `741,419` 字节。
  - `2026-11-27`（`--regenerate`）：run `c1d4607c376474f79a49a5f51fee22a5`，`action=published`、`model_calls=1`、`quality=partial`，日报 `1,934` 字节，完整依据附件 `687,170` 字节。
- **切换后核验**：`2026-11-29 00:58:55 +08:00` 触发计划任务 `AI Daily Report` 返回 `0`（`action=existing`、`target_date=2026-11-27`、`model_calls=0`、`duration_ms=1010`）。随后 `health_notify.ps1 -NoNotify` 与 `health --format json` 均返回 `warning`（退出码 `1`，`execution_status=succeeded`）：`REPORT_NOT_PUBLISHED=ok`、`RUN_ATTENTION=ok`（`pending=0`、`recent_failures=0`）、`SCAN_INDEX_INTEGRITY=ok`、`DISK_SPACE=ok`（`390.4 GiB`）、`PROCESSING_CACHE=ok`（`199,218,238` 字节）；仅因超大文件 `2026年/68- 波锋ERP专项/金蝶权限检查结果.xlsx`（`53,315,990` 字节 > `52,428,800` 上限）及节选受限保留 `REPORT_CONTENT_PARTIAL` 与 `HISTORICAL_REPORT_ATTENTION`（`2026-11-24`、`2026-11-27`，`missing_summary=false`）提示，`PERSONAL_REPORT_TOO_LARGE` 与近期失败运行已全部清零。
- **历史部署包保留**：`.releases/rust-20261125-health-lock-compact-01` 及更早版本与恢复包继续保留。

## 撞锁修复与引用预算优化版已部署（2026-11-25，上海时间）

**23:41 完成正式日报与健康检查任务原位切换至 `.releases/rust-20261125-health-lock-compact-01`。** 本版修复了健康补跑执行 `PRAGMA quick_check` 期间与 `09:00` 日报撞锁导致 `REPORT_DATABASE_FAILED` 的隐患（[health.rs](../rust/daily_report/src/health.rs) 新增基于 `ReportLock::is_held` 探测与 `Connection::get_interrupt_handle()` 中断的可让路校验，并在磁盘文件核验前提前释放 SQLite 读锁；[store/mod.rs](../rust/daily_report/src/store/mod.rs) 将 `busy_timeout` 提升至 30 秒并避免无效元数据写锁升级），同时优化了 `1,500` 字渲染上限下的引用链接预算（[daily_prompt.md](../templates/daily_prompt.md)、[daily_compact_prompt.md](../templates/daily_compact_prompt.md) 与 [bounded.rs](../rust/daily_report/src/model/personal/bounded.rs) 的保序子集校验 `retains_source_subset`）。

- **包校验与严格自检**：`build_windows_release.ps1` 与 `verify_windows_release.ps1` 核验通过（341 个文件、23,501,714 字节、`engine_build=d8d5b6cd04c40c3b28d784736ba9bebc999ddd2e7fb1600390d4af65c7941382`，3 项独立包验收通过）；正式配置 `config-rust` 通过 `doctor --strict`（`status=ok`、`database=ok`、`templates=3`、`model.calls=0`）。工作区全部 Rust 格式、Clippy 与锁定测试通过（364 passed, 0 failed, 8 ignored）。
- **备份、回退与任务切换**：切换前已完成 `reports.sqlite3` 一致性备份（`.artifacts/health-lock-compact-deployment-20261125/before/reports.sqlite3`，`sha256: 73680756e255cf870060451bb9716495645183cf6cc554ac3b7b21ac0c82e5c2`）并采集回退回执（`.artifacts/health-lock-compact-deployment-20261125/rollback/task-rollback.json`，切换前后回退预览均指向 `.releases/rust-20261122-offline-v2-1-01`）。两项任务通过 `Set-ScheduledTask` 原位更新动作，`check_daily_task.ps1` 回读 `MatchesPlan=true`、`Differences=[]`；实跑 `AI Daily Report` 耗时 1.5 秒退出 0（`action=existing`、`target_date=2026-11-24`、`model_calls=0`），`AI Daily Report Health` 耗时 20.4 秒完成（`execution_status=succeeded`）。
- **授权日报恢复**：使用新包重跑 `2026-11-23`（`run 9cf66dda37a736a5a24b0194732c556d`，1 次模型调用，恢复完整 5 项，已退出 `HISTORICAL_REPORT_ATTENTION`）与 `2026-11-24`（`run da6986de2b8ba5b88c0c38a2a020adc8`，1 次模型调用，恢复完整 6 项，`MODEL_COMPACTION_TOO_LONG` 与 `PERSONAL_OUTPUT_REDUCED` 已清除，仅保留 121 MiB 超大工作簿的 `FILE_SIZE_LIMIT` 范围提示）。

## 个人日报内核 v2.1 已部署并完成结案空间清理（2026-11-22，上海时间）

**16:49:58，正式日报和健康检查原位切换到 `.releases/rust-20261122-offline-v2-1-01`。** 候选包由干净源码提交 `12c2ee51` 构建（对应主干 `ae8dfe3e`），发布清单 SHA-256 为 `e5f4dc45d97041fcf6b14603f2b1442297d9eeb4eb73e9461bb6b36261344b27`，341 个文件核验通过。两项任务共用 `config-rust`，未修改任何配置；正式目录通过 `doctor --strict`（`templates=3`、`database=ok`、`model.calls=0`）。[部署回执](../.artifacts/kernel-v2-1-deployment-20261122/attempt-c687196c006449ceaac917eba32545a4/final-verification.json)

| 正式任务 | 通过 Windows 任务计划程序立即启动 | 下一次自然触发 |
| --- | --- | --- |
| 日报 | 16:50:22 启动，退出码 0。729 毫秒复用 11 月 21 日已发布日报（`action=existing`、`quality=no_changes`），模型调用 0 次 | 11 月 23 日 09:00 |
| 健康检查 | 16:50:24 启动，巡检执行成功。程序返回 2，任务返回 1。6 项业务检查与切换前一致（仍为 11 月 17/19/20 日既有历史告警，0 新增） | 11 月 22 日 23:00 |

两次实跑均关联计划任务触发、工作目录、执行程序与日志。[日报实跑](../.artifacts/kernel-v2-1-deployment-20261122/attempt-c687196c006449ceaac917eba32545a4/runtime/verified-daily.json) · [健康实跑](../.artifacts/kernel-v2-1-deployment-20261122/attempt-c687196c006449ceaac917eba32545a4/runtime/verified-health.json)

切换前已完成 `reports.sqlite3`、`scan_cache_v4.sqlite3`、`scan_index_rust_v3.sqlite3` 在线一致备份，并核对非凭据配置与 285 个发布文件哈希。实跑后 `reports.sqlite3` 整库逻辑指纹（`da912de9e887a9f122e342d515cc06b5e79628df38aa6224337b7af8b69caf8e`）、224 份日报 / 1 份周报 / 1 份月报 / 295 条运行记录 / 1,668 条调用明细、285 个发布文件及 `scan_index_rust_v3.sqlite3` 均逐项未变（新增真实模型调用 0 次）。`offline-v2-04` 与旧内核三期包完整保留，回退预览在切换前后逐字节一致。[备份清单](../.artifacts/kernel-v2-1-deployment-20261122/attempt-c687196c006449ceaac917eba32545a4/before/backup-manifest.json) · [业务核对](../.artifacts/kernel-v2-1-deployment-20261122/attempt-c687196c006449ceaac917eba32545a4/runtime/business-after.json) · [回退说明](../.artifacts/kernel-v2-1-deployment-20261122/attempt-c687196c006449ceaac917eba32545a4/ROLLBACK.md)

**结案空间清理同步完成。** 经逐路径校验无文档链接冲突、无 Git 追踪文件且无重解析点后，安全清理 `.artifacts/` 下 65 个可再生编译缓存、重写试验与重复搜索压测库目录（共 306,874 个文件、208.19 GiB）；`.artifacts` 占用由 **256.57 GiB 降至 48.37 GiB**（452,688 → 145,814 文件），D 盘可用空间由 **197.45 GiB 增至 395.48 GiB（实增 +198.02 GiB）**。同时移除已合入的外置 worktree 及 `codex/daily-kernel-v2`、`codex/daily-kernel-v2-1` 分支；全部 `.releases/`、`kernel-once-20261121/legacy/` 恢复归档及 `.artifacts/rust-migration/cargo-release/x86_64-pc-windows-msvc` 共享发布缓存保留。清理后复验正式包清单、严格自检、计划任务回读、回退预览及活动文档 `.artifacts` 链接均通过（0 断链）。[空间清理回执](../.artifacts/kernel-v2-1-deployment-20261122/cleanup-receipt.json)

## 个人日报内核 v2 已部署（2026-11-22，上海时间）

**12:46:51，正式日报和健康检查切换到 `.releases/rust-20261122-offline-v2-04`。** 发布清单 SHA-256 为 `bf27689c17127d01edb5b933aaf1e6be568c6cc6320fea755785922ce2a3f296`，341 个文件通过核验。原位更换两个任务的执行动作，已回读触发时间、运行账号、权限、时限及启用状态。两版共用 `config-rust`，新程序已通过严格自检，并在隔离目录各解析了一份 Office 和 PDF 样本。[部署回执](../.artifacts/kernel-v2-deployment-20261122/attempt-d5ef943fe618417ba5e08f38c5e14915/final-verification.json)

| 正式任务 | 通过 Windows 任务计划程序立即启动 | 下一次自然触发 |
| --- | --- | --- |
| 日报 | 12:48:30 启动，退出码 0。复用 11 月 21 日的已发布正文和附件，应用耗时 711 毫秒，模型调用 0 次 | 11 月 23 日 09:00 |
| 健康检查 | 12:49:15 启动，巡检执行成功。程序返回 2，任务返回 1。6 项业务结果与旧版一致，已有历史告警触发去重 | 11 月 22 日 23:00 |

两次实跑均关联了调度事件、进程编号、新目录中的实际 EXE 和应用日志。健康告警涉及 11 月 17 日和 19 日的解析缺口，以及 11 月 20 日的模型接口错误和总结缺失。[日报实跑](../.artifacts/kernel-v2-deployment-20261122/attempt-d5ef943fe618417ba5e08f38c5e14915/runtime/verified-daily.json) · [健康实跑](../.artifacts/kernel-v2-deployment-20261122/attempt-d5ef943fe618417ba5e08f38c5e14915/runtime/verified-health.json)

切换前已核验两个数据库的一致备份、非凭据配置、两项任务 XML 和权限，以及 285 个发布文件和 4,280 个快照的备份。实跑后，所有发布文件、现存快照和 1,668 条调用明细逐项相同。按七天保留规则，程序清除了 11 月 14 日一份已发布日报的两个过期快照引用字段，所指文件在备份前已不存在。在备份上重现该变化后，整份报告库的内容指纹与实库相同。[备份清单](../.artifacts/kernel-v2-deployment-20261122/attempt-d5ef943fe618417ba5e08f38c5e14915/before/backup-manifest.json) · [数据核对](../.artifacts/kernel-v2-deployment-20261122/attempt-d5ef943fe618417ba5e08f38c5e14915/runtime/verified-retention.json)

旧内核三期包及其 v3 扫描库完整保留。回退入口已在切换后验证，可将两个任务恢复到原程序并继续使用当前业务库。[回退说明](../.artifacts/kernel-v2-deployment-20261122/attempt-d5ef943fe618417ba5e08f38c5e14915/ROLLBACK.md) · [任务最终回读](../.artifacts/kernel-v2-deployment-20261122/attempt-d5ef943fe618417ba5e08f38c5e14915/runtime/task-final.json)

## 个人日报内核三期已部署（2026-11-22，上海时间）

**02:12:47 完成本机正式切换。** 日报和健康检查均已启用，使用 `.releases/rust-20261122-kernel-phase3-01`。程序由干净的源码提交 `c9f82f6` 构建，发布清单 SHA-256 为 `098b1ea3bf6803931aa0e8da0dab98fef4f74722e190ea52a8ff4f3da18d2eaa`。清单内 527 个文件核验通过，3 项独立程序包测试全部通过。[正式包记录](../.artifacts/kernel-phase3-release-20261122/release.json) · [切换回执](../.artifacts/kernel-phase3-deployment-20261122/attempt-e8227a96651e4dbc9edfba5ca2b96e29/switch.json)

两个正式任务的执行路径、账号、权限和触发时间均已回读。下一次日报计划于 11 月 22 日 09:00 汇总 11 月 21 日的材料，健康检查每天 11:00 和 23:00 运行。正式配置只更新了 Office 和 PDF 解析程序的路径。切换后，按该配置选择的两个进程在隔离目录各解析一份合成文件，图片文字识别关闭。部署验收新增真实模型调用 0 次。[日报任务核对](../.artifacts/kernel-phase3-release-20261122/check-task-daily.json) · [健康任务核对](../.artifacts/kernel-phase3-release-20261122/check-task-health.json) · [解析实测](../.artifacts/kernel-phase3-deployment-20261122/attempt-e8227a96651e4dbc9edfba5ca2b96e29/runtime/native-after.json)

11 月 22 日 09:00:01，Windows 计划任务实际启动了上述旧内核三期程序，日报退出码为 0。10:30 的只读业务快照比部署基线增加 1 份日报和 2 个发布文件，现有 224 份日报、1 份周报、1 份月报和 285 个发布文件。基线的 283 个发布文件哈希相同，1,668 条模型调用明细逐行相同。[当日业务核对](../.artifacts/kernel-v2-20261122/daily-observation-20261122-103010-833392/receipt.json)

个人日报内核 v2 的 Windows x64 包 `offline-v2-04` 已完成离线交付，36 项验收通过。真实模型请求和正式任务写入均为 0。该包的实测、压缩包及校验值见[v2 离线验收](plans/2026-11-22-kernel-v2-results.md)。[v2 三期计划](plans/2026-11-22-kernel-v2-three-phase-plan.md)

报告库和扫描库的内容指纹、283 个已发布文件的哈希均与切换前一致。数据库保有 223 份日报、1 份周报、1 份月报和 1,668 条模型调用明细。在正式数据库的一致副本上对同一目标日执行健康检查，7 项结果与二期相同，其中有 1 项历史报告错误和 1 项材料范围预警。[业务核对](../.artifacts/kernel-phase3-deployment-20261122/attempt-e8227a96651e4dbc9edfba5ca2b96e29/runtime/business-after.json) · [健康检查](../.artifacts/kernel-phase3-deployment-20261122/attempt-e8227a96651e4dbc9edfba5ca2b96e29/runtime/health-after.json)

二期包、原配置、任务定义及权限、两份数据库一致备份均可用于核验。隔离实测中，二期成功复用了三期使用过的检索索引，并从三期生成的测试日报中恢复了字节一致的正文和附件。[回退说明](../.artifacts/kernel-phase3-deployment-20261122/ROLLBACK.md) · [跨版本读写](../.artifacts/kernel-phase3-release-20261122/compat-_0bme2v2/result.json) · [正文和附件恢复](../.artifacts/kernel-phase3-release-20261122/recovery-hb71tpa2/result.json) · [三期同机性能与回归](plans/2026-11-22-kernel-phase3-results.md)

## 个人日报内核二期已部署（2026-11-21，上海时间）

**16:42:32 完成正式切换，16:42:45 通过即时核验。** 日报和健康检查均已启用并指向 `.releases/rust-20261121-kernel-phase2-01`。候选包清单中的 526 项文件全部匹配，SHA-256 为 `cde44cb6917f03a59706236ec70ecc23525dc4eda899f8b5da9a9543d2be2268`。三项程序同批构建，本地 25 项验收通过。单进程四批暖扫描中位数 53.96 毫秒，223 份日报首次建索引 3.11 秒，索引 41.95 MiB，独立热查询中位数 13.71 毫秒。[本地全量验收](../.artifacts/kernel-phase2-20261121/final-verification.json) · [正式切换回执](../.artifacts/kernel-phase2-deployment-20261121/switch.json)

正式配置 `config-rust` 仅更新了 Office 和 PDF 解析程序的路径。两个合成文件在隔离目录由正式配置选中的两个同版进程成功解析。图片文字识别（OCR）关闭，本次切换和自检新增真实模型调用 0 次。两项任务的时间、运行权限和时限均已回读核对。223 份日报、历史周报和月报、283 个发布文件及 1,668 条模型调用明细均与切换前匹配。[任务回读](../.artifacts/kernel-phase2-deployment-20261121/task-readback.json) · [解析实测](../.artifacts/kernel-phase2-deployment-20261121/runtime/native-after.json) · [业务核对](../.artifacts/kernel-phase2-deployment-20261121/runtime/business-after.json)

切换时的健康检查有 1 项历史错误和 1 项材料范围预警，7 项检查与切换前逐项一致。原包、三份非凭据配置、两项任务定义及权限、两个数据库和现存恢复快照均已备份核验。一期包 `.releases/rust-20261121-kernel-once-01` 可用于回退。[健康回读](../.artifacts/kernel-phase2-deployment-20261121/runtime/health-after.json) · [备份核验](../.artifacts/kernel-phase2-deployment-20261121/backup-verification.json) · [回退说明](../.artifacts/kernel-phase2-deployment-20261121/ROLLBACK.md)

本次交付以本地全量验收和正式切换即时核验收尾。正式日报每天 09:00 汇总前一天的材料，健康巡检每天 11:00 和 23:00 运行，均为上海时间。

## 日报内核优化包已部署（2026-11-21，上海时间）

**13:06:06 完成切换。** 正式版本目录为 `.releases/rust-20261121-kernel-once-01`。安装目录的 525 个文件通过发布清单核验，清单 SHA-256 与已验收的交付包一致。对应源码已提交为 `5e8c8e9`，交付包原样保留了提交前的构建元数据。两项任务都由 Windows 任务计划程序实际启动，均观察到新目录中的 `ai-daily-report.exe`。[正式验收记录](../.artifacts/kernel-once-deployment-20261121/final-verification.json)

| 正式任务 | 切换后实跑 | 下一次执行（上海时间） |
| --- | --- | --- |
| `AI Daily Report` | 13:06:49 启动，813 毫秒完成，退出码 0。复用 11 月 20 日已发布日报，新增模型调用 0 次。 | 11 月 22 日 09:00，汇总 11 月 21 日 |
| `AI Daily Report Health` | 13:08:33 启动，由新包内的健康脚本调用同包主程序。7 项检查与切换前一致，执行成功。原有告警触发健康程序返回 2、任务脚本返回 1，本次通知已去重。 | 11 月 21 日 23:00，此后每天 11:00 和 23:00 |

正式配置仍用 `config-rust`，两项任务的触发器、账号、权限、补跑设置和时限均已回读核对。Office 和 PDF 解析器均指向新包。使用该程序和正式扫描设置，在隔离目录成功解析两个合成文件，扫描库记录 `max_workers=2`，图片文字识别关闭。获授权的正式模型自检使用内置虚构文本，调用 1 次，4.389 秒成功。[双进程回读](../.artifacts/kernel-once-deployment-20261121/dual-worker-runtime.json) · [任务回读](../.artifacts/kernel-once-deployment-20261121/task-readback-final.json)

健康报告仍有 1 项历史错误和 1 项材料范围预警。11 月 17 日、19 日有解析缺口，11 月 20 日已有日报缺少总结。223 份日报、1 份周报、1 份月报的数据库记录逐字段一致，283 个已发布文件哈希均匹配。按既有保留规则压缩了 2 条旧调用明细，并清除了 14 条旧调用中的过期快照引用。永久计数仅因本次自检增加 1 次。原始明细和切换前的 43 个恢复快照已备份。[业务与调用核对](../.artifacts/kernel-once-deployment-20261121/business-final.json) · [备份与回退](../.artifacts/kernel-once-deployment-20261121/ROLLBACK.md)

## 详版个人日报已部署到本机正式环境（2026-11-21，上海时间）

**10:14:56 完成切换。** 正式包为 `.releases/rust-20261121-detailed-daily-01`，对应提交 `818433f`。468 个包文件、11 个模板和两个解析进程均已核验。日报和健康检查共用 `config-rust`，配置中仅替换 Office、PDF 两个解析程序路径。两项任务的运行账号、权限、触发器、补跑设置和运行时限均与切换前一致。[正式部署核验](../.artifacts/rich-daily-deployment-20261121/final-verification.json)

| Windows 任务 | 运行验证 | 下次计划（上海时间） |
| --- | --- | --- |
| `AI Daily Report` | 已启用、就绪。10:17:42 由任务计划程序实际启动，复用 11 月 20 日已发布日报，退出码 0，新增日报模型调用 0 次。 | 11 月 22 日 09:00，汇总 11 月 21 日 |
| `AI Daily Report Health` | 已启用、就绪。新版健康脚本用正式配置静默实跑，回读到两项正式任务。此次验收使用独立日志目录，保留正式通知状态。 | 11 月 21 日 11:00，此后每天 11:00、23:00 |

切换前后，正式健康检查均为 **1 项错误、1 项预警**。11 月 17 日和 19 日有解析缺口，11 月 20 日的模型接口错误导致已发布日报缺少总结。预警为已发布报告的材料范围限制。此次部署复用原有日报。使用内置虚构材料的接口自检成功，实际模型调用 1 次，耗时 3.708 秒。

223 份日报、1 份周报、1 份月报的数据库记录已逐字段核对，283 个已发布文件的哈希均与备份时一致。现有保留规则压缩了 9 条旧模型调用明细和 6 条非当前运行明细，原始明细可从切换前的一致备份读取。各日期永久调用计数仅 11 月 21 日因接口自检增加 1 次。

上一正式包 `.releases/rust-20261112-material-range-10x-01`、原配置、两项任务 XML、报告库与扫描库的一致备份均已核验。回退时须保留切换后的报告和调用记录。生成新版 v6 报告后，历史查询和原字节恢复继续使用支持 v6 的程序。[备份清单](../.artifacts/rich-daily-deployment-20261121/backup-manifest.json)

## 11 月 3 日日报已恢复，历史异常名单已清空（2026-11-14，Asia/Shanghai）

11 月 3 日日报已使用当前正式包 `.releases/rust-20261112-material-range-10x-01` 重新扫描并发布。针对当天 35 份 PDF，本次恢复通过进程环境变量将分类额度设为 1,750 页、文本提取额度设为 35 份；活动配置文件、两个计划任务及日常扫描设置保持。两次扫描预检均未调用模型，正式生成复用已核验的完整扫描。

**75 份文件均完成解析或文字可用性检查，0 项解析错误、0 项超时；42 份有效材料共 179,989 个字符，生成 5 项、546 字。** 原先 18 个来源不可用记录对应的文件均完成检查：原失败 XLS 已成功提取，17 份 PDF 的全部 195 页均已检查，未发现可提取文字。当天共有 33 份 PDF 未取得可用文字，继续保留材料范围说明，OCR 保持关闭。本次新增真实模型调用 **1 次，成功**，模型耗时 15.033 秒，命令总耗时 21.505 秒。

目标日期及当前日期的健康检查均为 **0 项错误、1 项预警**；`HISTORICAL_REPORT_ATTENTION` 已为 ok「没有未恢复的个人日报异常」，历史日期名单为空。唯一预警为 `REPORT_CONTENT_PARTIAL`，来自已保存的材料范围限制。健康脚本以 `-NoNotify` 实跑成功，`logs/health-2026-11-14.json` 与通知状态已更新，未发送通知。

正文、依据附件与数据库哈希一致。原有 265 份报告及附件中，仅 11 月 3 日正文发生替换，其余 **264 份文件原哈希保持**，其他日期的当前报告保持。旧 11 月 3 日运行和附件继续保留。运行期间，既有 8 MiB 审计明细容量规则压缩了 11 条旧模型调用明细及 8 条旧非当前运行；永久日期累计次数及摘要保持，11 月 3 日累计调用由 2 增至 3，其余日期累计保持。原明细均已纳入执行前数据库备份，仍在活动库中的 1,678 条旧调用明细逐字段保持。

配置、任务 XML、报告库与扫描库一致备份、旧正文及附件、处理缓存位于 `.artifacts/report-recovery-20261103-20261114/before`，哈希见[备份清单](../.artifacts/report-recovery-20261103-20261114/backup-manifest.json)。恢复证据见[最终核验](../.artifacts/report-recovery-20261103-20261114/final-verification.json)和[任务定义核对](../.artifacts/report-recovery-20261103-20261114/task-verification.json)。恢复历史明细时应保留本次新增运行、调用及累计记录。

## GB18030 已启用，11 月 12 日日报材料缺口已恢复（2026-11-14，Asia/Shanghai）

活动配置 `config-rust/settings.yaml` 已显式设置 `scanner.csv_encodings = [utf-8, utf-8-sig, gb18030]`。正式程序继续使用 `.releases/rust-20261112-material-range-10x-01`；两个计划任务的定义、启用状态和执行路径保持。实际扫描请求已回读确认三种编码生效。

11 月 12 日日报已重新扫描当前可见文件并发布：**76 份文件全部解析成功，选入 71 份材料、179,999 个字符，生成 5 项、554 字**。原先因编码失败的 CSV 已成功读取，向模型提供 903 个字符；另外 5 份无可用文字的文件按既有规则省略。本次新增真实模型调用 **1 次，成功**，模型耗时 16.9 秒；此前扫描预检的模型调用为 0。

目标日期与当前日期的健康检查均为 **0 项错误、2 项预警**。**11 月 12 日已退出历史恢复预警**，历史名单仅剩 11 月 3 日；另一项仍为材料提取范围限制。健康脚本以 `-NoNotify` 实跑成功，`logs/health-2026-11-14.json` 和通知状态已更新，未发送通知。

正文和依据附件哈希均与数据库记录一致。原有 263 份报告及附件中，仅目标日报正文发生替换，其余 **262 份文件原哈希保持**；旧日报运行、旧附件和原有 **1,688 条模型调用记录**均保留，其他日期的当前报告保持。

配置、两个任务 XML、报告库与扫描库一致备份、旧正文及附件、处理缓存位于 `.artifacts/csv-gb18030-recovery-20261114/before`，哈希见同级 [backup-manifest.json](../.artifacts/csv-gb18030-recovery-20261114/backup-manifest.json)。配置回退可恢复备份中的 `settings.yaml`；报告与数据库回退须保留本次新增运行及调用账本。验收见[最终核验](../.artifacts/csv-gb18030-recovery-20261114/final-verification.json)及[任务定义核对](../.artifacts/csv-gb18030-recovery-20261114/task-verification.json)。

## 十倍材料容量已正式生效（2026-11-12，Asia/Shanghai）

正式程序于 **11:32:27** 切换至 `.releases/rust-20261112-material-range-10x-01`，活动配置仍为 `config-rust`。Daily、Health 两项任务及配套解析程序已回读确认；触发时间、补跑设置、权限和时限保持。文件材料上限提高到 **180,000 字符**，人工补充保留 2,000 字符，总输入上限为 182,000 字符。

配套配置为单文件摘录 60,000 字符、Excel 每表 500 条行记录、PDF 50 页、解析上下文 5,000,000 字符、模型请求配置上限 1,600,000 字节、正文及依据附件合计 1,000,000 字节。实际扫描记录已核对这些数值。Excel 工作表和列数、摘要目标、扫描 120 秒及应用 300 秒时限保持；请求仍受已确认的模型上下文容量约束。

真实模型接口检查和 11 月 11 日日报预览均成功，新增 **2 次真实模型调用，全部成功**。预览观察 51 份文件、选入 **50 份材料、179,932 字符**，生成 **5 项、585 字**，全程 **24.964 秒**，其中模型调用 19.470 秒。预览单独留档，原有 **259 份报告与附件全部保持原哈希**；当前发布及历史报告数量保持。

**11:38:49** 经任务计划程序实际启动新版 Daily，**683 ms** 内复用既有日报，退出 0、模型调用 0。即时健康检查为 **0 项错误、2 项预警**，仍为 11 月 3 日历史解析缺口和当前发布报告的材料范围限制。下一次自然日报为 **2026-11-13 09:00**，汇总 11 月 12 日。

验证通过：505 项 Rust 工作区测试、3 项独立程序包验收、28 项 Windows 运维检查、格式与严格 Clippy，程序包 465 项文件核验通过。旧冻结输入的限额兼容、已有响应复用、大附件发布与恢复均有回归验证。同批隔离样本保持 51 份有效材料，材料由 17,986 增至 179,981 字符。证据见[最终核验](../.artifacts/material-range-10x-20261112/final-verification.json)。

配置、两项任务 XML、报告库与扫描库一致备份位于 `.artifacts/material-range-10x-20261112/deployment/before`，哈希见同级 `backup-manifest.json`。恢复旧提取限额的配置位于 `.artifacts/material-range-10x-20261112/rollback-config`，继续使用新版读取较大的依据附件；上一正式程序包完整保留。回退保留新增报告、预览及调用账本。

## 健康检查到期判断已修复，11 月 9 日日报已恢复（2026-11-11，Asia/Shanghai）

正式程序于 **09:17:31** 切换至 `.releases/rust-20261111-health-due-01`，活动配置仍为 `config-rust`。Daily、Health 两项任务及配套解析程序已回读确认；触发时间、补跑设置、权限和时限保持。模型连接继续使用本机 Magpie 的 `openai/gpt-6.1-terra`。

健康检查未指定日期时与日报调度共用目标日判断：09:00 前检查前天，09:00 起检查昨天。尚未发布的报告在计划时间加 300 秒运行预算内显示尚未到期；延迟补跑的实际运行仍在预算内时显示正在生成。预算到期后仍未发布继续报错，已发布文件校验和历史异常检查始终保留。正常运行不再立即计入待续运行告警。

11 月 9 日日报已重新扫描当前可见材料并发布：选入 **27 份材料、17,996 个字符，生成 3 项总结**。本次新增真实模型调用 **1 次，成功**；正文、依据附件、原报告和旧失败记录均已核验。原有 255 份报告文件与附件中，仅目标日报正文按授权替换，其余原文件哈希保持。

正式健康脚本以 `-NoNotify` 实跑成功，当前为 **0 项错误、2 项预警**：11 月 3 日的历史解析缺口及当前报告的材料提取范围限制。日报缺少有效总结的错误已解除。提前检查、09:00 生成窗口、延迟补跑、预算到期和历史失败保留均有边界测试；下一次自然早间补跑尚未发生。

验证通过：498 项 Rust 工作区测试、3 项独立程序包验收、28 项 Windows 任务检查、112 项健康通知检查、格式与严格 Clippy；发布包 465 项文件核验通过。证据见[最终核验](../.artifacts/health-due-20261111/final-verification.json)。配置、任务 XML、报告库和扫描库一致备份位于 `.artifacts/health-due-20261111/deployment/before`，哈希见同级 `backup-manifest.json`；上一正式包完整保留。回退只恢复程序路径及任务动作，保留新增报告和调用账本。

## 公司网关与 Magpie 双连接已生效（2026-11-08，Asia/Shanghai）

当前正式包为 `.releases/rust-20261108-model-services-02`，00:51:28 完成任务与解析程序路径切换，活动配置仍为 `config-rust`。默认连接为 `openai`：通过本机 Magpie 的 `http://127.0.0.1:3425/v1` 调用 `openai/gpt-6.1-terra`。`company` 保留原公司网关 `https://ai-gateway.fsdev.cn` 与 `deepseek-v4-flash`。两种连接已完成实机双向切换，最终回到 Magpie，切换本身零模型调用。

在项目目录执行 `scripts/set_model_service.ps1 -Service openai -Apply` 或 `-Service company -Apply`，会同步改变手工命令与定时任务读取的模型连接。连接参数保存于 `config-rust/model-services.json`，生效覆盖文件为 `config-rust/settings.windows.yaml`；私密凭据保存在本地 `.secrets.yaml`，这些文件均受 Git 忽略规则保护。Magpie 模式需要本机服务持续运行，公司模式仍需要公司网络或 VPN。完整用法见[连接选择说明](daily-report-operations.md#选择公司网关或-openai)。

新增 OpenAI `reasoning_effort` 参数支持；当前设置为 `none`，请求使用 `max_completion_tokens`。公司网关的请求参数、旧配置指纹和冻结请求恢复行为保持兼容。切换器在应用前验证凭据和模型验收记录，原子更新覆盖文件，并在回读失败时恢复原配置。

本次新增 **3 次真实模型调用，全部成功**：1 次虚构材料接口检查，以及 11 月 5、6 日日报恢复。两份恢复均重新扫描当前可见材料，并保留旧正文、附件、运行记录及调用账本。

| 目标日期 | 恢复结果 | 文件材料 | 模型调用 |
| --- | --- | --- | --- |
| 2026-11-05 | 4 项、546 字，正文与附件哈希匹配 | 23 份，17,960 字符 | 1 次 |
| 2026-11-06 | 4 项、525 字，正文与附件哈希匹配 | 5 份，17,886 字符 | 1 次 |

两份新报告均无模型失败缺口，`quality=partial` 仅保留 `EXCERPT_BOUNDED`、`PARSE_BOUNDED`。对最新已到期目标 11 月 6 日的健康检查为 **0 项错误、2 项预警**，分别来自材料范围与 11 月 3 日的既有历史解析缺口。Daily、Health 回读均符合计划，09:00 日报及 11:00/23:00 健康触发、补跑设置和权限保持。

验证通过：492 项 Rust 工作区测试、28 项 Windows 任务检查、3 项独立程序包验收、格式与严格 Clippy，最终发布包 465 项文件核验通过。完整记录见[最终核验](../.artifacts/personal-model-services-20261108/final-verification.json)。原配置、任务 XML、数据库与冻结材料备份位于同目录 `deployment-01/before`；最终脚本切换前的配置及任务备份位于 `deployment-02/before`。回退程序时应一并恢复相应的模型覆盖配置，业务数据和新增调用账本继续保留。

## 健康任务补跑已修复，日报恢复等待公司网络（2026-11-07，Asia/Shanghai）

正式程序于 **18:36:38** 切换至 `.releases/rust-20261107-health-catchup-01`，活动配置保持 `config-rust`。健康任务定义已补充 `StartWhenAvailable=true`，错过 11:00 或 23:00 后可在任务可运行时补执行；源码、正式任务和任务回读保持一致。两个任务的执行动作及配置中的两个解析程序路径已同步更新。触发时间、执行身份、权限、其他设置逐项保持。

| 项目 | 实际验证 | 下一次计划执行 |
| --- | --- | --- |
| `AI Daily Report` | 18:37:26 经任务计划程序启动完成，退出 0，复用既有报告，模型调用 0 | 2026-11-08 09:00 |
| `AI Daily Report Health` | 18:37:29 经任务计划程序启动完成，`execution_status=succeeded`；程序退出 2、任务退出 1，符合未恢复日报的告警状态 | 2026-11-07 23:00 |

本次通过 490 项 Rust 工作区测试、28 项 Windows 任务检查、2 项独立程序包验收、格式与严格 Clippy，463 项发布文件核验通过。正式配置通过 `doctor --strict`，数据库、9 份模板和两个解析程序通信正常。补跑设置已经回读，尚未经历下一次自然漏跑后的补执行。

11 月 5、6 日扫描预检分别取得 18、5 份材料，未再出现扫描未完成或解析程序通信失败。模型网关 `ai-gateway.fsdev.cn` 当前解析至公司内网 `10.1.250.37`，直连和现有代理均超时，因此尚未执行重新生成；两份原报告继续保留。11 月 3 日历史解析缺口也仍在原告警中。连接公司网络后可使用 `daily --target-date YYYY-MM-DD --regenerate --reason "..."` 恢复，原始运行和调用记录继续保留。

切换前配置、任务 XML、报告库与扫描库一致备份、处理缓存和历史冻结文件位于 `.artifacts/personal-recovery-20261107/deployment-01/before`，哈希见同级 `backup-manifest.json`；上一正式包 `.releases/rust-20261104-xls-formula-01` 保留。回退只恢复配置及任务 XML，保留当前业务数据和调用账本。验证证据见[本地验收](../.artifacts/personal-recovery-20261107/verification.json)、[任务实跑](../.artifacts/personal-recovery-20261107/deployment-01/scheduled-acceptance.json)和[最终核验](../.artifacts/personal-recovery-20261107/deployment-01/final-verification.json)。

## XLS 中文公式修复已正式切换（2026-11-04，Asia/Shanghai）

正式程序于 **17:47:09** 切换至 `.releases/rust-20261104-xls-formula-01`，活动配置保持 `config-rust`。本次将 calamine 从 0.36.1 固定升级到 0.37.0，修复 XLS 公式中 UTF-16 字符串长度计算错误导致解析进程退出的问题。两个解析程序路径及 Daily、Health 任务的执行动作和工作目录已更新；触发器、权限、启用状态和超时逐项保持。

修复包通过 490 项 Rust 工作区测试、2 项独立程序包验收、格式与严格 Clippy，463 项发布文件核验通过。正式配置通过 `doctor --strict`，9 份模板、报告库、扫描库及配套解析程序握手正常。

| 项目 | 本次实际验证 | 下一次计划执行 |
| --- | --- | --- |
| `AI Daily Report` | 17:48:11 经任务计划程序手动启动，退出 0；693 ms 内复用 11 月 3 日日报，模型调用 0 | 2026-11-05 09:00 |
| `AI Daily Report Health` | 新包健康脚本以 `-NoNotify` 手动执行成功，0 项错误、2 项既有材料预警；任务回读符合计划 | 2026-11-04 23:00 |
| 问题 XLS 原文件 | 已安装的 Office 解析程序退出 0，按现有预算提取 4,492 个字符、保留 63 条来源行范围；原文件哈希保持 | — |

11 月 3 日日报继续保留原生成结果，`HISTORICAL_REPORT_ATTENTION` 和 `REPORT_CONTENT_PARTIAL` 仍关联该报告的既有解析及覆盖缺口。本次切换新增真实模型调用 **0**；下一次自然生成尚未发生。

233 份报告及附件、33 份处理缓存文件、4,244 份历史冻结文件、11,071 份归档文件逐文件哈希保持。扫描库全部业务表保持；报告、运行和模型调用数量保持，现有到期清理规则仅清空 11 条运行和 10 条调用的过期文件引用，原记录已保存在切换前数据库备份中。

当前回退包 `.releases/rust-20261101-personal-only-01` 完整保留。配置、两项任务 XML、报告库与扫描库一致备份和冻结文件位于 `.artifacts/xls-parser-fix-20261104/deployment-01/before`，哈希见同级 [backup-manifest.json](../.artifacts/xls-parser-fix-20261104/deployment-01/backup-manifest.json)。回退仅恢复配置和程序路径，当前业务数据继续保留。完整证据见[部署最终核验](../.artifacts/xls-parser-fix-20261104/deployment-01/final-verification.json)和[修复验证记录](../.artifacts/xls-parser-fix-20261104/verification.json)。

## 前期空间清理记录（2026-11-03）

2026-11-03 空间清理更新：按用户明确授权，已删除部署前回滚副本、历史数据库恢复压缩包、退役采集恢复包及 57 个旧发布目录。当前运行包 `rust-20261101-personal-only-01` 保持；另保留 `rust-20261029-summary-1500-01`，用于仍需旧程序提供的历史档案维护。正式数据、当前配置和验收记录保持。下文所述已删除备份的位置仅代表当时的历史状态，相关回滚副本已无法用于恢复。

## 个人日报收敛版已正式切换（2026-11-01，Asia/Shanghai）

源码已收敛为个人日报工具，周月报生成、旧通用日报、批量补跑、覆盖修复及 OCR 命令退役。历史检索、归档查询核验与备份、已保存正文和附件恢复继续可用；新增 `repair-output --run-id` 恢复旧日报及周月报。

本地通过 488 项工作区测试、两项独立程序包验收、格式与严格 Clippy、26 项任务契约、6 项日扫脚本和 112 项健康通知检查。十组固定语料对照的首次解析中位数由 477.08 ms 变为 460.01 ms，缓存复用由 69.24 ms 变为 70.12 ms，峰值工作集基本持平，均在 5% 回退门槛内。

正式程序于 **00:55:52** 切换至 `.releases/rust-20261101-personal-only-01`，活动配置保持 `config-rust`。主程序、Office/PDF 解析程序和健康脚本均来自已验收的 `personal-ablation-20261101-final` 包。仅更新两项任务的执行动作与工作目录、配置中的两个解析程序路径；触发器、权限、启用状态和超时逐项保持。

| 任务 | 本次实际执行 | 下次计划执行 |
| --- | --- | --- |
| `AI Daily Report` | 00:56:13 启动，退出 0；663 ms 内复用 10 月 30 日日报，模型调用 0 | 2026-11-01 09:00，目标日期 10 月 31 日 |
| `AI Daily Report Health` | 00:56:33 启动，执行成功；程序退出 2、任务退出 1，原因见下文 | 2026-11-01 11:00，之后每天 11:00、23:00 |

凌晨手动触发时，日报按最近已到期的 09:00 日程选择 10 月 30 日；健康检查默认选择昨天 10 月 31 日，因此记录 `REPORT_NOT_PUBLISHED`。该日日报尚未到今天 09:00 的生成时间。健康程序实际退出码和预期均为 2，脚本执行状态为 `succeeded`，通知关注状态使任务返回 1。另以 `health --target-date 2026-10-30` 验证已到期报告，结果为 **0 项错误、1 项既有材料覆盖预警** `REPORT_CONTENT_PARTIAL`。新包下一次自然生成尚未发生。

包内 460 条文件清单核验通过，正式配置通过 `doctor --strict`（9 份模板、两个解析程序握手、报告库和扫描库）。切换复用既有模型自检记录，本次新增真实模型调用 **0**，调用记录保持 1,668 条，运行记录保持 272 条，202 份日报、1 份周报和 1 份月报保持。

225 份报告及附件、4,244 份历史冻结文件、11,071 份归档文件逐文件哈希保持；扫描数据库全部业务表保持。现有 7 天处理缓存规则清理 3 份到期文件，并释放 4 条已结束运行和 7 条调用的过期文件引用；运行内容、调用状态与用量保持，过期文件已保存在切换前备份中。

切换前配置、两项任务 XML、报告库与扫描库一致备份、冻结文件及逐文件哈希位于 `.artifacts/personal-ablation-20261031/deployment-01/before` 和同级 [backup-manifest.json](../.artifacts/personal-ablation-20261031/deployment-01/backup-manifest.json)。上一正式包 `.releases/rust-20261029-summary-1500-01` 完整保留。回退只恢复程序路径、任务动作与配置，当前数据库及新增业务数据继续保留，详见[备份与回退](windows-deployment.md#备份与回退)。

本次证据：[部署最终核验](../.artifacts/personal-ablation-20261031/deployment-01/final-verification.json)、[已到期报告健康检查](../.artifacts/personal-ablation-20261031/deployment-01/health-published-target.json)、[消融结果](plans/2026-10-31-personal-ablation-results.md)和[交付记录](../.artifacts/personal-ablation-20261031/delivery.json)。原始基线、逐项补丁、恢复源码与已验收候选包一并保留。


## 前一版本记录：日报正文字数硬上限提升至 1,500 字并恢复 10 月 28 日日报（2026-10-29，Asia/Shanghai）

正式程序于 **11:35:36** 更新正式配置、**11:36:49** 完成两项任务注册，切换至 `.releases/rust-20261029-summary-1500-01`，活动配置仍为 `config-rust`。两个计划任务的执行动作与工作目录、配置中的 Office/PDF 解析程序路径同步指向新包；触发器、权限、启用状态和超时逐项保持。

新生成个人日报仍以 420～560 字为目标、最多 5 项，正文字符硬上限由 600 提升至 **1,500**。初稿不超过 1,500 字时直接发布，不再进入精简步骤、不记内容缺口、不触发历史恢复告警；只有超过 1,500 字才进入独立精简步骤，精简失败继续按优先级缩减整项并保留下一步计划。本轮识别出旧规则的结构性问题：10 月 29 日 09:00 的初稿为 5 项 913 字，精简两次均照抄原稿，旧校验判为无效后按 600 字硬减量，丢弃 2 项非计划事项，日报仅剩 2 项 346 字，并产生 `MODEL_RESPONSE_INVALID` 缺口与历史恢复告警。新规则不再把「初稿未精简」当作缺口。历史 v4/v5 计划、历史提示词字节及其响应校验保持原样，仍按 5 项/600 字浓缩。

| 任务 | 本次实际执行 | 下次计划执行 |
| --- | --- | --- |
| `AI Daily Report` | 11:38:05 启动，退出 0；复用 10 月 28 日已发布日报，未调用模型 | 2026-10-30 09:00，目标日期 10 月 29 日 |
| `AI Daily Report Health` | 11:38:26 启动，退出 1（预期 warning）；**0 项错误、1 项预警** | 2026-10-29 23:00 |

唯一预警 `REPORT_CONTENT_PARTIAL` 仅来自既有材料覆盖边界（`EXCERPT_BOUNDED` 34 条、`PARSE_BOUNDED` 31 条，选择阶段 omissions 为空）；`HISTORICAL_REPORT_ATTENTION` 已回到 ok「没有未恢复的个人日报异常」。健康程序实际退出码与预期退出码均为 1。

10 月 28 日日报已按新口径重新生成：`daily --target-date 2026-10-28 --regenerate --reason "..."` 发布 run `6a73339e467e14e7e69da5ba036491bd`，5 项、正文 990 字、单次模型调用、无任何 `MODEL_` 缺口；`quality=partial` 仅因材料覆盖边界。`data/reports/2026-10/2026-10-28.md` 由 1,957 字节增至 3,705 字节，新附件 32,389 字节，原附件字节保留。

切换后业务表：200 条日报、1 份周报、1 份月报、270 条运行记录、1,666 条模型调用记录。10 月 29 日 09:00 的 3 次调用及精简失败响应仍作为恢复前证据保留在运行、调用账本与快照中。处理缓存 19,849,741 字节。

新包通过 `scripts/verify_windows_release.ps1` 完整文件清单核验（471 个文件），`doctor --strict` 通过（20 份模板、同版解析程序握手、报告库与扫描库），`doctor --check-model` 记录 1 次成功调用（run `128eefd68cfb6f8a5e0829c20ead3cb9`）。源码侧通过格式检查、严格 Clippy 与锁定工作区测试，并新增 1,500 字边界、913 字初稿直接发布、精简失败保留完整初稿的回归覆盖。

本次证据：[部署最终核验](../.artifacts/personal-summary-extension-20261029/deployment-01/final-verification.json)、[恢复运行与报告核对](../.artifacts/personal-summary-extension-20261029/deployment-01/regenerate-2026-10-28.json)、[任务安装回读](../.artifacts/personal-summary-extension-20261029/deployment-01/check-daily.json)。配置、任务 XML、报告库及扫描库一致备份位于同一部署目录的 `before`，哈希见 [backup-manifest.json](../.artifacts/personal-summary-extension-20261029/deployment-01/backup-manifest.json)。

上一版本 `.releases/rust-20261028-summary-compact-01` 完整保留。回退仅恢复程序路径、任务动作和配套配置，继续保留当前业务数据库及新增数据，详见[备份与回退](windows-deployment.md#备份与回退)。

## 前一版本记录：日报精简版本已切换并实跑验证（2026-10-28，Asia/Shanghai）

以下保留 10 月 28 日当时的验收结果；当前规则、正式版本和任务状态以本页上方的 10 月 29 日记录为准。

正式程序于 **14:31:33** 切换至 `.releases/rust-20261028-summary-compact-01`，活动配置为 `config-rust`。日报任务、健康检查脚本、主程序及 Office/PDF 解析程序均指向同一新包。现有任务仅更新执行动作；触发器、权限、启用状态和超时设置逐项核对保持。

| 任务 | 本次实际执行 | 下次计划执行 |
| --- | --- | --- |
| `AI Daily Report` | 14:33:21 启动，退出 0；585 ms 内复用 10 月 27 日已发布日报；已启用、Ready | 2026-10-29 09:00，目标日期 10 月 28 日 |
| `AI Daily Report Health` | 14:33:24 启动，退出 1；7419 ms 内正常完成；已启用、Ready | 2026-10-28 23:00 |

上述执行由 Windows 任务计划程序实际启动。两项日志均为 `execution_status=succeeded`；健康检查为 **0 项错误、1 项预警**，唯一预警 `REPORT_CONTENT_PARTIAL` 来自已发布日报的材料覆盖及旧版事项缩减记录。健康程序的实际退出码与预期退出码均为 1。日报继续每天 09:00 执行，保留 `StartWhenAvailable` 和 6 分钟时限；健康检查继续每天 11:00、23:00 执行。

当时的规则（已于 10 月 29 日把正文硬上限提升至 1,500 字，见上）：新生成日报超过 600 字时，先进入独立精简步骤，保留全部事项、顺序、来源及下一步计划；精简失败才缩减低优先级的非计划事项。该策略仅适用于当时的新生成日报；本次实跑复用了既有发布，新增真实模型调用 **0**。10 月 28 日 09:00 的自然执行仍使用更早版本；当版新版本下一次自然生成尚未发生。

正式配置通过 `doctor --strict`，数据库、两个解析程序通信和 18 份模板均正常。部署前通过格式检查、严格 Clippy、568 项工作区测试及 2 项独立程序包测试；工作区常规忽略 3 项，其中 2 项程序包验收已单独执行。604 字原稿先精简、精简失败保留计划等回归已用本地模型替身验证。新包 469 条文件清单已核验。

切换前后的业务表数量一致：199 份日报、1 份周报、1 份月报、267 条运行记录、1,661 条模型调用记录。217 份报告与附件逐文件哈希保持。处理缓存由 52 份快照变为 51 份：10 月 20 日已完成日报的一份旧输入按现有 7 天规则到期清理，数据库中的过期快照引用同步释放，其余运行字段和已发布报告保持；剩余 51 份快照的大小及哈希一致。

本次证据：[部署最终核验](../.artifacts/personal-summary-compaction-20261028/deployment-01/final-verification.json)、[正式任务实跑](../.artifacts/personal-summary-compaction-20261028/deployment-01/scheduled-verification.json)、[健康快照](../.artifacts/personal-summary-compaction-20261028/deployment-01/health-final.json)、[部署前离线验收](../.artifacts/personal-summary-compaction-20261028/final-verification.json)。配置、任务 XML、报告库及扫描库一致备份位于同一部署目录的 `before`，哈希见 [backup-manifest.json](../.artifacts/personal-summary-compaction-20261028/deployment-01/backup-manifest.json)。

上一版本 `.releases/rust-20261027-collection-clean-01` 完整保留。回退仅恢复程序路径、任务动作和配套配置，继续保留当前业务数据库及新增数据，详见[备份与回退](windows-deployment.md#备份与回退)。

## 前一版本记录：每日扫描生效与旧采集残留清理（2026-10-27，Asia/Shanghai）

以下保留 10 月 27 日当时的验收结果；当前正式版本和任务状态以本页上方的 10 月 28 日记录为准。

正式程序于 **18:55:23** 切换至 `.releases/rust-20261027-collection-clean-01`，活动配置为 `config-rust`。主程序、Office/PDF 解析程序及任务脚本属于同一发布包。

| 任务 | 时间与作用 | 实际回读 |
| --- | --- | --- |
| `AI Daily Report` | 每天 09:00 扫描并汇总前一天 | 已启用、Ready；一个日历触发 |
| `AI Daily Report Health` | 每天 11:00、23:00 巡检 | 已启用、Ready |

日报保留 `StartWhenAvailable`，无登录、日内重复或失败自动重启触发。下一次自然日报为 **2026-10-28 09:00，目标日期 2026-10-27**，尚未观察该次自然执行。扫描以文件修改时间筛选，保存读取时的上下文；无法还原已经覆盖或删除的日内版本，具体材料边界见[日报说明](daily-report-operations.md)。

本轮再次清理了旧配置、历史维护脚本和文档中的残留。14 项采集频率、窗口、队列并发、复制预算及归档输入分组配置已删除，当前程序遇到这些字段会明确报错。旧处理缓存访问、变化准备辅助函数和队列日志字段已移除；压缩与去重维护仅核对 Daily、Health。旧采集验收、性能脚本和采集窗口测试已删除，源码有逐文件核验的恢复备份。当前文档统一说明每日扫描，旧操作规程移入有日期的历史记录。

Collect、Parse 两个任务已注销，检查全部与本项目关联的任务后仅发现上述两项。`collect`、`archive drain/retry/activate-schedule/recover`、`daily --source archive` 及 collect/parse 任务类型均被拒绝。旧配置目录 `config-rust/archive-collector`、旧处理目录 `data/daily_cache/archive` 和旧日内包 `.releases/rust-20261027-health-repair-01` 均未重新出现。前轮删除与恢复清单见[退役最终核验](../.artifacts/personal-collection-retirement-20261027/final-verification.json)。处理缓存保持 **10,479,669 字节，约占 1 GiB 的 0.98%**。

18:55 经任务计划程序实际执行新版 Daily、Health。Daily 在 **546 ms** 内复用 10 月 26 日发布，任务退出 0；Health 正常完成，程序与任务退出 1。当前检查为 **0 error、1 warning**，唯一预警 `REPORT_CONTENT_PARTIAL` 来自原 10 月 26 日材料缺口。本轮真实模型调用新增 **0**。

全部 1,660 条模型调用记录、198 份日报、1 份周报、1 份月报及 266 条运行记录保持；五张历史业务表、215 份报告文件、冻结快照和 `data/archive` 长期证据索引哈希保持。报告库与扫描库完整性正常、外键错误为 0。归档模块保留历史查询、内容核验和存储维护；历史字段及提取身份只服务已保存证据，不创建采集缓存、不恢复后台队列。

验收通过：565 项工作区测试、2 项独立程序包测试、14 项旧配置字段拒绝回归、格式检查、严格 Clippy；Windows 运维 26 项、健康脚本 112 项、日扫任务 6 项检查及个人配置一致性检查；历史去重维护 19 项和压缩调度窗口 13 项测试。程序包 467 条文件清单核验通过，活动配置通过 `doctor --strict`。工作区测试常规忽略 3 项，其中两项独立程序包验收已单独执行通过。

本轮证据：[最终核验](../.artifacts/personal-collection-residue-20261027/final-verification.json)、[残留审计与修改清单](../.artifacts/personal-collection-residue-20261027/residue-audit.json)、[注册任务实跑](../.artifacts/personal-collection-residue-20261027/scheduled-verification.json)、[健康快照](../.artifacts/personal-collection-residue-20261027/health-final.json)。源码恢复包为同目录 `source-before.zip`，729 个文件均已核验；运行配置、任务 XML 和快照位于 `deployment-01/before`。该处历史数据库副本已纳入下述无损归档，原路径可按恢复索引还原。

本轮可回退到保留的 `.releases/rust-20261027-collection-retired-02`，步骤见[备份与回退](windows-deployment.md#备份与回退)。更早的退役、部署和恢复记录见[历史运行状态](archive/history/runtime-through-20261027.md)与[旧采集操作归档](archive/history/collection-operations-through-20261027.md)。

2026-10-27 的追加空间清理已将 27 个静态数据库副本无损归档，并删除 46,832 个与保留原件内容一致的测试材料副本。15 份不同内容的数据库均通过解压校验；恢复索引、压缩包、恢复程序和原件清单位于 `.artifacts/project-space-cleanup-20261027/phase2`。具体恢复方法见[恢复说明](../.artifacts/project-space-cleanup-20261027/phase2/RECOVERY.txt)，磁盘收益和完整核验见[清理核验](../.artifacts/project-space-cleanup-20261027/phase2/final-verification.json)。
