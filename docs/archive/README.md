# 历史归档索引

本目录保留各阶段原始数据、失败记录、决策和结论。文中的“当前”“待完成”和命令均属于记录时点。正式运行与验收统一见[当前状态](../current-state.md)。契约文件继续保留在 docs/contracts。

## 2026-12-06 退役开发资料

26 个文件共 103,841 字节，来自提交 `45a03663` 的 Windows 工作树。ZIP 保留原相对路径和磁盘上的原始字节，含旧扫描库脚本、6 份日报测试样本及其清单、17 份旧扫描契约和 1 份历史基准清单。旧清单里的历史哈希按当时记录保留，本次还原使用逐文件原始字节哈希。[归档包](development-assets-20261206/assets.zip) · [原路径、字节数与 SHA-256 清单](development-assets-20261206/manifest.json)

从仓库根目录执行以下 PowerShell 命令，可在新的临时目录还原并核对全部文件。

```powershell
$archiveDir = 'docs/archive/development-assets-20261206'
$manifest = Get-Content -Raw -Encoding UTF8 -LiteralPath "$archiveDir/manifest.json" | ConvertFrom-Json
$zip = Join-Path $archiveDir $manifest.archive
if ((Get-FileHash -LiteralPath $zip).Hash -ne $manifest.sha256) { throw 'Archive hash mismatch' }
$restored = Join-Path ([IO.Path]::GetTempPath()) ('daily-report-archive-' + [guid]::NewGuid())
Expand-Archive -LiteralPath $zip -DestinationPath $restored -ErrorAction Stop
foreach ($file in $manifest.files) {
    $path = Join-Path $restored $file.path
    if ((Get-Item -LiteralPath $path -ErrorAction Stop).Length -ne $file.bytes -or
        (Get-FileHash -LiteralPath $path -ErrorAction Stop).Hash -ne $file.sha256) {
        throw "File mismatch: $($file.path)"
    }
}
$restored
```

## 归档日报、迁移与覆盖记录

- [截至 2026-10-27 的历史运行记录](history/runtime-through-20261027.md)
- [旧日内采集与补解析操作](history/collection-operations-through-20261027.md)

- [Use performance-first hybrid fallback for Rust Office parsing](adr/0001-performance-first-hybrid-office-fallback.md)
- [AI Daily Report 错误与覆盖优化方案](history/AI_Daily_Report_错误与覆盖优化方案_v1.0.md)
- [变化归档与可追溯日报：性能验收](history/archive-performance-20261017.md)
- [错误与覆盖优化执行记录](history/coverage-optimization-execution.md)
- [覆盖优化 V27 当前状态](history/coverage-optimization-v27-status.md)
- [六个月历史日报补录验收记录](history/daily-report-backfill-evidence.md)
- [自动文件证据日报实施验收记录](history/daily-report-implementation-evidence.md)
- [AI Daily Report 每日自动总结行动计划](plans/2026-10-12-daily-report-deepseek-action-plan.md)
- [AI Daily Report 错误与覆盖优化详细执行计划](plans/2026-10-12-error-and-coverage-execution-plan.md)
- [六个月历史日报补录行动计划](plans/2026-10-12-six-month-daily-backfill.md)
- [AI Daily Report 真实样本质量修复计划](plans/2026-10-13-real-sample-quality-repair.md)
- [AI Daily Report 真实样本恢复执行计划](plans/2026-10-13-real-sample-recovery.md)
- [AI Daily Report Rust 统一实现执行计划](plans/2026-10-14-rust-execution-plan.md)
- [AI Daily Report Rust 统一实现产品计划书](plans/2026-10-14-rust-product-plan.md)
- [Rust 正式切换材料](plans/2026-10-15-rust-cutover.md)
- [Rust 迁移行为与验收对照](plans/2026-10-15-rust-migration-evidence.md)
- [变化归档与可追溯日报：实施记录](plans/2026-10-17-change-archive.md)

## 旧 Python 运行参考

- [AI Daily Report](python-context-2026-10-17.md)
- [自动文件证据日报：使用与恢复](python-daily-operations-2026-10-15.md)
- [审计日报生成器 v5.0](python-runtime-readme-2026-10-15.md)
- [Native scanner and parser backends](python-scanner-backends-2026-10-17.md)
- [Windows x64 native release, deployment, and rollback](python-windows-deployment-2026-10-15.md)

## 更早的设计与实施材料

- [Project Cleanup and Storage Unification Implementation Plan](plans/2026-04-29-project-cleanup-and-storage-unification.md)
- [Scanner Optimization and Performance Roadmap Implementation Plan](plans/2026-05-11-scanner-optimization-and-performance-roadmap.md)
- [Weekly Seven-Section Template Implementation Plan](plans/2026-05-11-weekly-seven-section-template-implementation.md)
- [Context Scheduler Implementation Plan](plans/2026-05-24-context-scheduler.md)
- [Light Text Parser Implementation Plan](plans/2026-05-24-light-text-parser.md)
- [Office / PDF Parser Backend Implementation Plan](plans/2026-05-24-office-pdf-parser-backend.md)
- [Scanner Cache Scope And Fast Lane Implementation Plan](plans/2026-05-24-scanner-cache-scope-and-fast-lane.md)
- [Scanner Performance Evidence Implementation Plan](plans/2026-05-24-scanner-performance-evidence.md)
- [Rust Discovery Backend Implementation Plan](plans/2026-05-25-rust-discovery-backend.md)
- [Rust Office Oxide Parser Implementation Plan](plans/2026-05-25-rust-office-oxide-parser.md)
- [Bounded XLSX Preview Implementation Plan](plans/2026-05-26-bounded-xlsx-preview.md)
- [Python Wheel With Bundled Rust Binaries Implementation Plan](plans/2026-05-26-python-wheel-rust-binaries.md)
- [Rust Office Cold-Scan Hybrid Fallback Implementation Plan](plans/2026-06-10-rust-office-cold-scan-hybrid-fallback.md)
- [Scanner Index Refactor Implementation Plan](plans/2026-06-11-scanner-index-refactor.md)
- [Windows-first Rust Scanner Core Migration Implementation Plan](plans/2026-07-15-windows-first-rust-scanner-core.md)
- [CLI 分层最终状态](plans/2026-08-07-cli-split.md)
- [配置与 services 分层最终状态](plans/2026-08-07-config-services-boundaries.md)
- [PDF Rust 迁移基准门禁实施计划（阶段 7）](plans/2026-08-07-pdf-rust-gate.md)
- [Native scanner 性能验证](plans/2026-08-07-performance-verification.md)
- [ReportRunner 最终实现](plans/2026-08-07-report-runner.md)
- [Python 3.13.13 与 pytest 工具链最终状态](plans/2026-08-07-uv-pytest-toolchain-migration.md)
- [Scanner Foundation 实施计划（Plan 1）](plans/2026-08-08-scanner-foundation.md)
- [Scanner BudgetedContextScheduler 核心 实施计划（Plan 2）](plans/2026-08-08-scanner-scheduler-core.md)
- [Scanner Python session + 性能门禁 实施计划（Plan 4）](plans/2026-08-08-scanner-session-gates.md)
- [Scanner 快照 + Inspect v2 实施计划（Plan 3）](plans/2026-08-08-scanner-snapshot-inspect.md)
- [轻量清理实施计划](plans/2026-08-10-light-cleanup.md)
- [最大化保留文件原文的上下文压缩改进 — Implementation Plan](plans/2026-08-10-max-preserve-context.md)
- [项目整理与存储统一设计](specs/2026-04-29-project-cleanup-and-storage-unification-design.md)
- [FileScanner 单文件解析超时设计](specs/2026-04-30-file-scanner-per-file-timeout-design.md)
- [扫描器优化与性能提升设计](specs/2026-05-11-scanner-optimization-and-performance-roadmap-design.md)
- [周报七段式模板改造设计](specs/2026-05-11-weekly-seven-section-template-design.md)
- [Context Scheduler 设计草案](specs/2026-05-24-context-scheduler-design.md)
- [Light Text Parser Design](specs/2026-05-24-light-text-parser-design.md)
- [Office / PDF Parser Backend Design](specs/2026-05-24-office-pdf-parser-design.md)
- [Scanner Cache Scope And Fast Lane Design](specs/2026-05-24-scanner-cache-scope-and-fast-lane-design.md)
- [Scanner Performance Evidence Design](specs/2026-05-24-scanner-performance-evidence-design.md)
- [Rust Discovery Backend Design](specs/2026-05-25-rust-discovery-backend-design.md)
- [Rust Office Oxide Parser Backend Design](specs/2026-05-25-rust-office-oxide-parser-design.md)
- [Bounded XLSX Preview Design](specs/2026-05-26-bounded-xlsx-preview-design.md)
- [Python Wheel With Bundled Rust Binaries Design](specs/2026-05-26-python-wheel-rust-binaries-design.md)
- [Rust CLI JSON Contract Module Design](specs/2026-06-10-rust-cli-json-contract-module-design.md)
- [Rust Office Cold-Scan Hybrid Fallback Design](specs/2026-06-10-rust-office-cold-scan-hybrid-fallback-design.md)
- [Cold Scanner Run Module Design](specs/2026-06-11-cold-scanner-run-module-design.md)
- [Scanner / Index 拆分重构收尾设计](specs/2026-06-11-scanner-index-refactor-design.md)
- [ReportRunner 深模块设计（最终）](specs/2026-07-17-deep-report-run-module-design.md)
- [Config / services 最终依赖规范](specs/2026-08-07-config-services-boundaries.md)
- [PDF 解析迁移基准门禁证据](specs/2026-08-07-pdf-rust-gate-evidence.md)
- [report-run 行为冻结矩阵（迁移前）](specs/2026-08-07-report-runner-characterization.md)
- [工具链与应用结构最终设计](specs/2026-08-07-uv-pytest-toolchain-migration-design.md)
- [最终验证口径](specs/2026-08-07-uv-pytest-toolchain-migration-verification.md)
- [Scanner 预算感知解析 + 缓存策略 + PDF 分类 设计规格（修订版 v4）](specs/2026-08-08-scanner-budget-aware-cache-and-pdf-performance-design.md)
- [轻量清理设计(2026-08-10)](specs/2026-08-10-light-cleanup-design.md)
- [设计：最大化保留文件原文的上下文压缩改进](specs/2026-08-10-max-preserve-context-design.md)

## 个人日报收敛前的操作记录

- [日报、批量修复与 OCR 原操作说明](history/daily-report-operations-through-20261031.md)
- [归档优化与清理原操作说明](history/change-archive-through-20261031.md)
