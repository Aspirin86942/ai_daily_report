# Repository Guidelines

## Current State and Retained Compatibility
- Read [current runtime and acceptance state](docs/current-state.md) before operational work. Inspect actual task/configuration readback rather than historical preparation records.
- Preserve the matched Python/PyO3 recovery archives, saved configurations, .venv, old packages and their own workers. The source retirement and its authorized recovery gate are recorded in docs/plans/2026-11-21-kernel-optimization.md. Keep unfinished runs, response ledgers, snapshots, databases and archive evidence.
- Preserve current extraction coverage and keep OCR disabled unless explicitly authorized. Production tasks, model calls, follow-ups, Git publication and old-version deletion require the existing scoped authorization; documentation and local tests do not extend it.
- Preserve user and other-task changes. Historical evidence is indexed in [docs/archive](docs/archive/README.md); it retains the status and measurements of each recorded date.

## Project Structure and Contracts

- [架构地图](docs/architecture/deentropy-map.md)列出模块、状态所有者及完整依赖图的导出命令。[决策记录](docs/architecture/deentropy-adr.md)说明历史兼容边界，[治理任务池](docs/architecture/deentropy-progress.md)记录已验收的批次和待确认事项。
- The v2 workspace has three members. `rust/daily_report` owns the CLI, daily workflow, scan scheduler and cache, business store, search and publication. `rust/daily_parsers` implements file discovery, in-process text and Office parsing, shared evidence types and PDF frames. `rust/pdf_worker` hosts PDFium and optional OCR.
- `run_report` and its alias `run_daily` share the [personal daily entry point](rust/daily_report/src/run/personal/mod.rs). Evidence sending permissions, historical byte restoration, model accounting and frozen replay remain part of the report application.
- Build both executables in one Cargo invocation. The framed PDF protocol is v1. The official phase-three release and older packages use their own matching workers. Keep the compiler, build profile, parser inputs, selected pages, parser quotas and PDFium identity in the relevant build or cache identities.
- archive retains historical immutable originals, full-text extractions and report evidence under data_dir/archive using schema v1. Archive reports/frozen inputs use v4 and model plans v5; scan reports and historical recovery remain supported. Cache retention must never remove archive evidence.
- `report.profile=personal` uses daily scan input; historical frozen inputs retain their serialized formats. The active daily scan runs once at 09:00 for the previous Shanghai calendar day, with a 120-second scan budget. In v2, the default CPU concurrency is capped at four. PDF subprocesses share that budget. Explicit single-worker settings are honored. 1,800,000 file characters leave room for 2,000 user characters. Reuse native structured excerpts and preserve parser coverage gaps. Scan evidence is a frozen current observation selected by modification time, not an archive version or proof of all changes that day. Scan reports use `data_dir/daily_cache` under a shared processing lock. New v2 reports keep the v6 publication representation. New frozen inputs use v7 and model plans v8. Preserve historical v6 inputs with v7 plans and their own prompt bytes. Historical scan reports and inputs v5 and plans v6 retain their original validation and replay rules. Missing profile in historical report data remains evidence and is omitted when serialized to preserve old fingerprints; effective new configuration defaults to personal. Keep the historical archive APIs explicit.
- Personal scan schedules contain one 09:00 calendar trigger, with StartWhenAvailable and no logon, catchup or restart triggers. Collect/Parse commands, task kinds and their execution modules are retired. Health reads only Daily/Health and checks the scanner index. Historical reports and audit evidence remain readable.
- Personal input allows 1,800,000 file characters and 2,000 user characters. Freeze every admitted evidence block and its source ranges before selecting the model request. New v2 reports limit the rendered body to 20,000 Unicode scalar values. Preserve the original 1,500-character limit and attachment reservation when replaying v7 inputs without a frozen body limit. The independently frozen attachment retains all admitted evidence and its source ranges. Current summary and evidence Markdown total at most 10,000,000 bytes. Keep the 1,000,000-byte historical rendering limit and accept the original capacity when replaying frozen plans. Freeze both views in the input template and persist attachment bytes/hash in the report; publish the immutable attachment before the summary, restore missing attachments from the report DB, and preserve externally modified files. No cumulative model call, token or cost quotas. Calls, including previews and unknown results, remain audited; date counts survive detail compaction. Processing files plus reservations are bounded by 7 days/1 GiB, with a 72 MiB control pool; diagnostic detail is 30 days/8 MiB plus personal JSONL logs 30 days/2 MiB.
- Personal daily work stops starting new operations at 270 seconds, closes within the 300-second application budget, and needs a scheduler limit of at least 360 seconds. Filesystem calls can block; external termination does not prove a result was saved. Scan discovery and parsing obey the native scanner limits and retain explicit coverage gaps.
- Personal communication failures stop after one request in that run. Scheduled daily runs target only the previous day. Manual regeneration uses current visible files; frozen input recovery does not rescan. Historical issues remain visible after material/detail expiry and clear only when the current publication resolves them. Manual replacement uses `daily --regenerate --reason "..."` without extra-call grants. Each logical step still has bounded retries and the run deadline; permanent usage and prior evidence are retained. Legacy quota settings and artifact fields are accepted only for compatibility and never block calls.
- New prompts require short conclusions, supporting details, scope, units, certainty and block citations. Preserve cited evidence before supplementary material within the shared 10,000,000-byte publication budget and record omitted ranges. Frozen v6 model plans retain their original prompt bytes, five-item/600 or 1,500-character limits, separate compaction audit and next-step protection.
- The scan cache in `rust/daily_report/src/scan/cache.rs` uses its own file `scan_cache_v4.sqlite3`. Keep the earlier v3 index available with the old package.
- templates/ contains embedded prompts and MiniJinja report templates. Packaged copies must match compiled bytes. Track config/settings.example.yaml only; effective settings and secrets remain local.
- data/ stores databases and generated reports; logs/ stores runtime logs. Rust integration tests live under each package's tests/. tests/windows_operations.ps1 uses scheduler doubles. Standalone Python verification tools cover Rust build identity, synthetic facts and historical storage maintenance.

## Build, Test, and Development Commands
- The Rust release runs on Windows x64 without Python. The archived Python runtime uses CPython `3.13.13`. Preserve its paired recovery materials.
- `ai-daily-report.exe --config-dir <directory> doctor --strict` validates config, templates, databases, workers and the pinned PDFium DLL without network calls.
- `ai-daily-report.exe --config-dir <directory> daily -i "..."` generates a daily report. Add `--no-save` for an audited preview.
- Daily reports default to the previous completed calendar day. Prefer `--target-date YYYY-MM-DD`; `--date` remains a deprecated alias. `--dry-run` prepares input locally without model calls, while `--no-save` generates an audited preview.
- `weekly`, `monthly`, `backfill`, `coverage` and `ocr` generation workflows are retired and fail explicitly. New configuration defaults to personal; explicit evidence configuration is retained for historical queries and restoration.
- `repair-output --target-date YYYY-MM-DD` restores daily output; mutually exclusive `--run-id <id>` also restores saved historical weekly/monthly output without generation.
- `ai-daily-report.exe --config-dir <directory> health [--target-date YYYY-MM-DD] [--format json|text]` checks Daily/Health task context, scanner index, published report and attachment hashes, pending/failed runs, disk and database integrity without model calls; exit codes 0 healthy, 1 warning, 2 unhealthy.
- The health task (`-Kind health`) runs `scripts/health_notify.ps1` at 11:00 and 23:00. Rust atomically writes `log_dir/health-YYYY-MM-DD.json`; PowerShell reads an explicit UTF-8 `health --scheduled --output` file, adds two task readbacks and records execution/notification failures separately. Resolved historical failures remain in their original ledger.
- `cargo test --manifest-path rust/Cargo.toml --workspace --locked` verifies the Rust workspace.
- Build debug workers and examples before integration tests. Put the pinned `pdfium.dll` and, for OCR acceptance, the three hash-verified weights/dictionary in `ocr-models/` beside the PDF worker. Source identity changes require rebuilding the CLI and its PDF worker together.
- `scripts/build_windows_release.ps1` builds the two v2 executables with static CRT in the shared `.artifacts/rust-migration/cargo-release` target directory and verifies the complete manifest. Reuse this default for normal releases and retain full debug information in the development cache. Never use the live legacy worker directory as its output.
- Final gates: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, and the locked workspace tests, all with `--manifest-path rust/Cargo.toml`.

## Coding Style & Naming Conventions
- Rust style: use `cargo fmt`, ordinary modules and explicit types; avoid alternate parsers or automatic recovery frameworks.
- Use `snake_case` for functions/variables, `PascalCase` for classes, and `UPPER_SNAKE_CASE` for constants.
- Keep report business logic in `daily_report`; reuse the native scanner and worker process controls.

### Architecture Naming Conventions
- `Scheduler`: 表示一次运行中的策略编排，不表示后台常驻任务、定时器或 daemon。
- `Planner`: 表示生成计划、预算或 profile，不执行重 I/O、解析或持久化副作用。
- `Classifier`: 表示对文件、上下文或 workload 做确定性分类，不做 I/O 副作用。
- `Parser`: 表示具体文件内容解析，输入文件和预算，输出可审计的解析结果。
- `Backend`: 只用于 parser backend 命名，例如 `light_text_v2`、`rust_office_oxide_v2`、`rust_pdfium_v3`，不用于业务服务命名。
- `Compressor`: 表示确定性上下文压缩，不调用 LLM，不重新解析文件。
- `Store` / `IndexStore`: 表示 SQLite 持久化、索引和 cache 载体，不承载业务流程判断。
- `Run`: 表示一次 CLI 命令执行、一次 scanner run 或一次 context 构建。
- `Decision`: 表示单个文件在一次 context run 中的策略选择和审计原因。
- 产品讨论中可以把 scanner、parser、compressor 理解成“能力代理”，但代码命名优先使用 `Scheduler`、`Planner`、`Parser`、`Compressor`、`Store` 等确定性术语，避免把职责边界写虚。
- Scanner backend changes must keep `parser_backend` separate from `worker_lane`; benchmark summaries should prove both the parser that produced content and the lane where it executed.
- `.xlsx` reports `rust_xlsx_bounded_v2`; `.docx` / `.pptx` use `rust_office_oxide_v2`; explicitly enabled `.doc` / `.ppt` use `rust_legacy_office_v3`; true XLS uses `rust_xls_calamine_v3`, and PDF uses `rust_pdfium_v3`. Each real format has one Rust path. Retired fallback options are rejected.
- Backend, timeout, and parser-budget changes must participate in the Rust-normalized scanner profile and cache identity to prevent stale parse-cache reuse.

## Testing Guidelines
- Rust tests cover parsing, schemas, report templates, SQLite state transitions, actual bounded worker processes and local HTTP fixtures. No real model calls without explicit cost authorization.
- Use isolated data/config for verification. Actual scheduled acceptance is separate evidence from local tests. Current deployment and retirement scope live in `docs/current-state.md`; earlier scan-version cleanup gates remain in `docs/archive/history/runtime-through-20261027.md`.

## Commit & Pull Request Guidelines
- Git history is minimal; no strict convention yet. Use short, imperative commit messages (e.g., "Add weekly scan limits").
- PRs should include a clear summary, linked issues (if any), and notes on config changes or template updates.

## Configuration & Security
- Do not commit API keys. Use `config/.secrets.yaml`, `DEEPSEEK_API_KEY`, or `OPENAI_API_KEY`.
- Change only the explicitly selected configuration directory. Verify current task/configuration readback before authorized operational changes.
- LLM backend is selectable via `llm.provider` (`deepseek` or `openai`). For DeepSeek, set `DEEPSEEK_API_KEY` (or `api.deepseek_api_key` in `config/.secrets.yaml`). For OpenAI, set `OPENAI_API_KEY` (or `api.openai_api_key` in `config/.secrets.yaml`) and use a model that supports JSON schema output (e.g., `gpt-4o-mini`).

## Collection retirement
- The 2026-10-27 retirement removes the disabled Collect/Parse tasks, their dedicated configuration, personal archive cache and their retired release as listed in docs/current-state.md. Hashed recovery ZIPs live under .artifacts/personal-collection-retirement-20261027. Preserve current scan snapshots, published report bytes, attachments, call ledgers and data/archive.
- Archive modules now serve retained evidence queries/validation and backup only; no collection, queue drain, new archive daily input or automatic historical catchup. ReportSource::Archive remains serializable for frozen history but is not a CLI value. Retired collection configuration fields are rejected. Retained parser identity source and compatibility entries remain historical references; archive diff selects shared saved extraction profiles without requiring live workers. Archive optimize/prune execute through retained old packages only.
