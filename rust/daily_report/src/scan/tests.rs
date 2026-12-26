use super::cache::{CacheBatch, CachedNegative};
use super::snapshot::snapshot_key;
use super::*;
use crate::scan::sources::ScannedFile;
use daily_parsers::{
    contract::{ClassifyStatus, WorkerLane},
    settings::ParseStatus,
};
use serde_json::json;
use std::time::UNIX_EPOCH;
use std::{
    fs::{self, FileTimes},
    io::Write,
};

fn fixture_config(tmp: &Path, settings: serde_json::Value, pdf: Option<&Path>) -> ScannerConfig {
    let input = tmp.join("input");
    fs::create_dir_all(&input).unwrap();
    ScannerConfig {
        work_dir: input,
        scan_db_path: tmp.join("cache").join(cache::CACHE_FILENAME),
        scanner_settings: serde_json::from_value(settings).unwrap(),
        pdf_worker_path: pdf.map_or_else(|| tmp.join("ai-daily-pdf-worker.exe"), Path::to_owned),
    }
}

fn fixture(tmp: &Path, settings: serde_json::Value, pdf: Option<&Path>) -> Scanner {
    Scanner::open(fixture_config(tmp, settings, pdf)).unwrap()
}

fn request() -> ScanRequest {
    ScanRequest {
        start_date: NaiveDate::from_ymd_opt(1970, 1, 1).unwrap(),
        end_date: NaiveDate::from_ymd_opt(2099, 12, 31).unwrap(),
        utc_window: None,
    }
}

const OBSERVED_AT: DateTime<Utc> = DateTime::from_timestamp(1_800_000_000, 0).unwrap();

fn run(scanner: &Scanner) -> ScanResult {
    let scan = scanner.build_context_at(&request(), OBSERVED_AT).unwrap();
    assert_scan_result(&scan);
    scan
}

fn run_benchmark(scanner: &Scanner) -> (ScanResult, Vec<ScanBenchFile>) {
    let (scan, observed) = scanner
        .build_context_for_benchmark(&request(), OBSERVED_AT)
        .unwrap();
    assert_scan_result(&scan);
    assert_eq!(scan.files.len(), observed.len());
    assert_eq!(
        scan.stats.parse_attempt_count,
        observed
            .iter()
            .filter(|trace| trace.parse_attempted)
            .count() as u64
    );
    assert_eq!(
        scan.stats.classify_attempt_count,
        pdf_runtime(&observed).filter(|pdf| pdf.attempted).count() as u64
    );
    for (file, trace) in scan.files.iter().zip(&observed) {
        if !trace.parse_attempted || file.parse_status == ParseStatus::NotParsed {
            assert_eq!(trace.parse_duration_ms, 0);
        }
        let error = trace
            .final_diagnostic
            .as_ref()
            .map(|entry| entry.error_code);
        assert_eq!(
            file.pdf_error_code,
            error.filter(|_| file.extension == ".pdf")
        );
    }
    (scan, observed)
}

fn assert_scan_result(scan: &ScanResult) {
    assert_ne!(scan.status, EngineStatus::Error, "{:?}", scan.warnings);
    assert_eq!(
        scan.stats.rendered_chars,
        scan.files
            .iter()
            .map(|file| file.excerpt.chars as u64)
            .sum::<u64>()
    );
}

fn pdf_runtime(observed: &[ScanBenchFile]) -> impl Iterator<Item = &PdfRuntime> {
    observed.iter().filter_map(|file| file.pdf_runtime.as_ref())
}

fn by_path(scan: &ScanResult) -> Vec<&ScannedFile> {
    let mut files: Vec<_> = scan.files.iter().collect();
    files.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    files
}

#[cfg(windows)]
fn offline_fixture(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_OFFLINE};
    fs::write(path, "offline fixture").unwrap();
    let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // Only synthetic files in a temporary NTFS directory, never a user's sync root.
    assert_ne!(
        unsafe { SetFileAttributesW(name.as_ptr(), FILE_ATTRIBUTE_OFFLINE) },
        0
    );
}

#[cfg(windows)]
#[test]
fn on_demand_filters_offline_entries_before_admission_and_reports_unavailable_sources() {
    let tmp = tempfile::tempdir().unwrap();
    let scanner = fixture(
        tmp.path(),
        json!({
            "cloud_files_policy":"on_demand", "max_file_size_mb":1,
            "allowed_extensions":[".md"], "ignored_patterns":["~$*"], "excluded_dirs":["private"]
        }),
        None,
    );
    let root = tmp.path().join("input");
    fs::create_dir(root.join("private")).unwrap();
    for name in [
        "a.md",
        "big.md",
        "old.md",
        "~$draft.md",
        "private/hidden.md",
        "other.zip",
    ] {
        offline_fixture(&root.join(name));
    }
    let writable = |file: &str| {
        fs::OpenOptions::new()
            .write(true)
            .open(root.join(file))
            .unwrap()
    };
    writable("big.md").set_len(1_048_577).unwrap();
    writable("old.md")
        .set_modified(UNIX_EPOCH + Duration::from_secs(86400))
        .unwrap();
    fs::write(root.join("z.md"), "available").unwrap();
    let mut req = request();
    req.start_date = NaiveDate::from_ymd_opt(2000, 1, 1).unwrap();
    let scan = scanner.build_context(&req).unwrap();
    let files = by_path(&scan);
    assert_eq!(
        files
            .iter()
            .map(|f| f.relative_path.as_str())
            .collect::<Vec<_>>(),
        ["a.md", "big.md", "z.md"]
    );
    assert_eq!(files[0].parse_status, ParseStatus::Error);
    assert_eq!(files[1].reason, Some("file_size_policy"));
    assert!(files[2].excerpt.text.contains("available"));
    assert!(scan
        .warnings
        .iter()
        .all(|w| w.error_code != ErrorCode::DiscoveryEntryUnreadable));
    // 没有同步客户端的替身在读取后仍处于脱机状态，不能冒充已可用的材料。
    assert!(scan
        .warnings
        .iter()
        .any(|w| w.error_code == ErrorCode::SourceGuardUnavailable
            && w.message
                .contains("cloud file still unavailable after read")));
    let local = fixture(tmp.path(), json!({"allowed_extensions":[".md"]}), None);
    assert_eq!(local.build_context(&req).unwrap().files.len(), 1);
}

#[cfg(windows)]
#[test]
fn exhausted_candidate_slots_do_not_request_cloud_content() {
    let tmp = tempfile::tempdir().unwrap();
    let scanner = fixture(
        tmp.path(),
        json!({
            "cloud_files_policy":"on_demand","max_candidate_files":1
        }),
        None,
    );
    let root = tmp.path().join("input");
    fs::write(root.join("a.md"), "first").unwrap();
    offline_fixture(&root.join("b.md"));
    let scan = run(&scanner);
    let files = by_path(&scan);
    assert_eq!(files.len(), 2);
    assert_eq!(files[1].reason, Some("semantic_file_quota_exhausted"));
    assert!(scan.warnings.is_empty());
}

#[cfg(windows)]
#[test]
fn failed_recall_spends_the_download_quota_but_keeps_a_local_slot_open() {
    let tmp = tempfile::tempdir().unwrap();
    let scanner = fixture(
        tmp.path(),
        json!({"cloud_files_policy":"on_demand", "max_candidate_files":1}),
        None,
    );
    let root = tmp.path().join("input");
    offline_fixture(&root.join("a.md"));
    offline_fixture(&root.join("b.md"));
    fs::write(root.join("c.md"), "available").unwrap();
    let scan = run(&scanner);
    let files = by_path(&scan);
    assert_eq!(files[0].parse_status, ParseStatus::Error);
    assert_eq!(files[1].reason, Some("semantic_file_quota_exhausted"));
    assert!(files[2].excerpt.text.contains("available"));
    assert_eq!(scan.warnings.len(), 1);
}

fn assert_same_admission(left: &ScanResult, right: &ScanResult) {
    assert_eq!(left.files.len(), right.files.len());
    assert_eq!(
        left.source_profile.observed_at_utc,
        right.source_profile.observed_at_utc
    );
    for (a, b) in left.files.iter().zip(&right.files) {
        assert_eq!(a.source_id, b.source_id);
        assert_eq!(a.relative_path, b.relative_path);
        assert_eq!(a.extension, b.extension);
        assert_eq!(a.size_bytes, b.size_bytes);
        assert_eq!(a.modified_at_utc, b.modified_at_utc);
        assert_eq!(a.raw_sha256, b.raw_sha256);
        assert_eq!(a.excerpt_sha256, b.excerpt_sha256);
        assert_eq!(a.excerpt.text, b.excerpt.text);
        assert_eq!(a.excerpt.chars, b.excerpt.chars);
        assert_eq!(a.excerpt.truncated, b.excerpt.truncated);
        assert_eq!(a.parser_backend, b.parser_backend);
        assert_eq!(a.worker_lane, b.worker_lane);
        assert_eq!(a.parse_status, b.parse_status);
        assert_eq!(a.parse_truncated, b.parse_truncated);
        assert_eq!(a.reason, b.reason);
        assert_eq!(a.priority, b.priority);
        assert_eq!(a.ocr_tag, b.ocr_tag);
        assert_eq!(a.excerpt.audit, b.excerpt.audit);
        assert_eq!(a.excerpt.units, b.excerpt.units);
        assert_eq!(a.excerpt.read_ranges, b.excerpt.read_ranges);
        assert_eq!(a.excerpt.ranges, b.excerpt.ranges);
        assert_eq!(a.excerpt.omitted_ranges, b.excerpt.omitted_ranges);
        assert!(a.benchmark_blocks().eq(b.benchmark_blocks()));
        assert_eq!(
            a.coverage_limits(&left.source_profile),
            b.coverage_limits(&right.source_profile),
            "{}",
            a.relative_path
        );
    }
}

#[test]
fn scanner_validates_configuration_and_request_before_scanning() {
    let tmp = tempfile::tempdir().unwrap();
    let config = fixture_config(tmp.path(), json!({}), None);
    let mut invalid_settings = config.clone();
    invalid_settings.scanner_settings.max_workers = Some(0);
    let mut relative_worker = config.clone();
    relative_worker.pdf_worker_path = PathBuf::from("relative-worker.exe");
    let mut wrong_database = config.clone();
    wrong_database.scan_db_path = tmp.path().join("cache/old.sqlite3");
    for invalid in [invalid_settings, relative_worker, wrong_database] {
        assert_eq!(
            Scanner::open(invalid).err().unwrap().code,
            "SCANNER_INVALID_CONFIGURATION"
        );
    }

    let scanner = Scanner::open(config).unwrap();
    let start_date = NaiveDate::from_ymd_opt(2026, 1, 2).unwrap();
    let end_date = start_date.succ_opt().unwrap();
    let start = start_date.and_hms_opt(0, 0, 0).unwrap().and_utc();
    let end = end_date.and_hms_opt(0, 0, 0).unwrap().and_utc();
    let valid = ScanRequest {
        start_date,
        end_date,
        utc_window: Some((start, end)),
    };
    for request in [
        ScanRequest {
            start_date: end_date,
            end_date: start_date,
            utc_window: None,
        },
        ScanRequest {
            utc_window: Some((end, start)),
            ..valid
        },
        ScanRequest {
            utc_window: Some((start, start)),
            ..valid
        },
    ] {
        assert_eq!(
            scanner.build_context(&request).err().unwrap().code,
            "SCANNER_INVALID_CONFIGURATION",
            "{request:?}"
        );
    }
    assert!(!scanner.cache_dir.join(cache::CACHE_FILENAME).exists());

    for (name, modified) in [("first.md", start), ("outside.md", end)] {
        let mut file = File::create_new(tmp.path().join("input").join(name)).unwrap();
        file.write_all(b"# Amount\n42 CNY\n").unwrap();
        file.set_times(FileTimes::new().set_modified(modified.into()))
            .unwrap();
    }
    let scan = scanner.build_context(&valid).unwrap();
    assert_eq!(scan.status, EngineStatus::Ok);
    assert_eq!(scan.files.len(), 1);
    assert_eq!(scan.files[0].relative_path, "first.md");
    assert!(scan.files[0].excerpt.text.contains("42 CNY"));
}

#[test]
fn discovery_root_errors_and_deadline_keep_distinct_verdicts_without_a_snapshot() {
    let temp = tempfile::tempdir().unwrap();
    let mut config = fixture_config(temp.path(), json!({}), None);
    let missing = temp.path().join("missing");
    let ordinary_file = temp.path().join("not-a-directory");
    fs::write(&ordinary_file, "file").unwrap();
    for (path, deadline, code, status) in [
        (
            &missing,
            false,
            ErrorCode::WorkDirNotFound,
            EngineStatus::Error,
        ),
        (
            &ordinary_file,
            false,
            // 已存在的普通文件由发现层返回 InvalidInput，不能改变历史诊断码。
            ErrorCode::DiscoveryEntryUnreadable,
            EngineStatus::Error,
        ),
        (
            &missing,
            true,
            ErrorCode::StageDeadlineExhausted,
            EngineStatus::Partial,
        ),
    ] {
        config.work_dir.clone_from(path);
        let mut scanner = Scanner::open(config.clone()).unwrap();
        if deadline {
            // 仅在配置校验后注入已经耗尽的阶段预算，避免依赖本机目录遍历速度。
            scanner.daily_profile.execution.discovery_timeout_ms = 0;
        }
        let scan = scanner.build_context_at(&request(), OBSERVED_AT).unwrap();
        assert_eq!(scan.status, status);
        assert_eq!(scan.warnings.len(), 1);
        let warning = &scan.warnings[0];
        assert_eq!(warning.error_code, code);
        assert_eq!(warning.stage, DiagnosticStage::Discovery);
        assert_eq!(warning.file_path.as_deref(), path.to_str());
        assert!(warning.retryable && warning.backend.is_none());
        assert!(scan.files.is_empty());
        assert!(!scan.stats.snapshot_hit);
        assert_eq!(scan.stats.parse_cache_all_hit, None);
        assert_eq!(scan.stats.parse_attempt_count, 0);
        assert!(!config.scan_db_path.try_exists().unwrap());
    }
}

#[test]
fn discovery_uses_default_custom_or_empty_filename_filters() {
    let tmp = tempfile::tempdir().unwrap();
    let names = [
        ".env.local.md",
        "audit.key",
        "audit.pem",
        "audit.tmp",
        "notes.md",
        "~$draft.md",
    ];
    let input = tmp.path().join("input");
    fs::create_dir(&input).unwrap();
    let config_dir = tmp.path().join("config");
    fs::create_dir(&config_dir).unwrap();
    for name in names {
        fs::write(input.join(name), "sample").unwrap();
    }
    // Admit the test extensions so the filename filters alone determine discovery.
    let mut settings = json!({"allowed_extensions": [".md", ".tmp", ".key", ".pem"]});
    let discovered = |settings: &serde_json::Value| {
        let file = json!({"paths": {"work_dir": "input"}, "scanner": settings});
        fs::write(config_dir.join("settings.yaml"), file.to_string()).unwrap();
        let config =
            crate::config::AppConfig::load_with_env(tmp.path(), None, &Default::default()).unwrap();
        let scan = run(&Scanner::open(config.scanner_config()).unwrap());
        by_path(&scan)
            .into_iter()
            .map(|file| file.relative_path.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(discovered(&settings), ["notes.md"]);
    settings["ignored_patterns"] = json!(["audit.*"]);
    assert_eq!(
        discovered(&settings),
        [".env.local.md", "notes.md", "~$draft.md"]
    );
    settings["ignored_patterns"] = json!([]);
    assert_eq!(discovered(&settings), names);
}

#[test]
fn worker_count_changes_throughput_without_changing_admission_or_ranges() {
    let tmp = tempfile::tempdir().unwrap();
    let files: Vec<_> = (0..9)
        .map(|index| {
            let text: String = (0..220)
                .map(|line| {
                    format!(
            "Material {index} row {line:03}: amount 1200 CNY, approvals and units apply. {}\n",
            "All project owners must verify their totals. ".repeat(2)
        )
                })
                .collect();
            (format!("file-{index:02}.md"), text)
        })
        .collect();
    let mut first: Option<ScanResult> = None;
    for workers in [1, 2, 4, 8] {
        let root = tmp.path().join(format!("workers-{workers}"));
        let scanner = fixture(
            &root,
            json!({
                "max_workers":workers,
                "text_max_chars":60_000,
                "total_max_chars":180_000,
            }),
            None,
        );
        for (name, text) in &files {
            let mut file = File::create_new(root.join("input").join(name)).unwrap();
            file.write_all(text.as_bytes()).unwrap();
            file.set_times(
                FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            )
            .unwrap();
        }
        let cold = run(&scanner);
        assert_eq!(cold.stats.parse_attempt_count, files.len() as u64);
        assert_eq!(cold.stats.parse_cache_lookup_count, files.len() as u64);
        assert!(!cold.stats.snapshot_hit);
        assert!(cold
            .files
            .iter()
            .all(|file| { !file.excerpt.text.is_empty() && file.excerpt.ranges.is_some() }));
        assert!(cold.stats.rendered_chars <= 180_000);
        assert!(cold.stats.rendered_chars > 160_000);
        let warm = run(&scanner);
        assert_eq!(warm.stats.parse_attempt_count, 0);
        assert!(warm.stats.snapshot_hit);
        assert_same_admission(&cold, &warm);
        if let Some(first) = &first {
            assert_same_admission(&cold, first);
        } else {
            first = Some(cold);
        }
    }
}

const WORD_SAMPLE: &[u8] =
    include_bytes!("../../../../tests/fixtures/worker_documents/modern_sample.docx");

#[test]
fn office_admission_keeps_csv_text_fallback_on_first_scan_cache_and_snapshot() {
    let temp = tempfile::tempdir().unwrap();
    let scanner = fixture(temp.path(), json!({}), None);
    let input = b"item,amount\ninvoice,120\n\"unfinished";
    fs::write(temp.path().join("input/partial.csv"), input).unwrap();
    let first = run(&scanner);
    let file = &first.files[0];
    assert_eq!(file.parse_status, ParseStatus::Success);
    assert_eq!(file.extension, ".csv");
    assert_eq!(file.parser_backend, ParserBackend::LightTextV2.as_str());
    assert_eq!(file.worker_lane, WorkerLane::RustCore.as_str());
    assert_eq!(file.raw_sha256, Some(sha256_hex(input)));
    assert!(file.excerpt.text.contains("invoice,120"));
    assert_eq!(
        file.coverage_limits(&first.source_profile)["evidence_audit"]["detected_format"],
        "text"
    );
    let cached = run(&fixture(
        temp.path(),
        json!({"total_deadline_ms": 80_000}),
        None,
    ));
    assert!(!cached.stats.snapshot_hit);
    assert_eq!(cached.stats.parse_cache_all_hit, Some(true));
    assert_same_admission(&first, &cached);
    let replay = run(&scanner);
    assert!(replay.stats.snapshot_hit);
    assert_same_admission(&first, &replay);
}

#[test]
fn office_admission_preserves_name_hash_and_actual_route_on_scan_cache_and_snapshot() {
    let workbook = include_bytes!("../../../daily_parsers/tests/office/fixtures/settlement.xlsx");
    let binary = include_bytes!("../../../../tests/fixtures/worker_documents/legacy_sample.xls");
    let cases = [
        ("same.pptx", WORD_SAMPLE, "docx", "rust_office_oxide_v2"),
        ("other.xls", WORD_SAMPLE, "docx", "rust_office_oxide_v2"),
        ("sheet.xls", workbook, "xlsx", "rust_xlsx_bounded_v2"),
        ("binary.docx", binary, "xls", "rust_xls_calamine_v3"),
    ];
    let temp = tempfile::tempdir().unwrap();
    let scanner = fixture(temp.path(), json!({}), None);
    let input = temp.path().join("input");
    for (name, bytes, ..) in cases {
        fs::write(input.join(name), bytes).unwrap();
    }
    let first = run(&scanner);
    assert_eq!(first.status, EngineStatus::Ok, "{:?}", first.warnings);
    assert_eq!(first.files.len(), cases.len());
    assert_eq!(first.stats.parse_attempt_count, cases.len() as u64);
    for (name, bytes, format, backend) in cases {
        let file = first
            .files
            .iter()
            .find(|file| file.relative_path == name)
            .unwrap();
        assert_eq!(file.extension, &name[name.rfind('.').unwrap()..]);
        assert_eq!(file.parse_status, ParseStatus::Success);
        assert_eq!(file.parser_backend, backend);
        assert_eq!(file.worker_lane, WorkerLane::RustOfficeInProcess.as_str());
        assert_eq!(file.raw_sha256, Some(sha256_hex(bytes)));
        let limits = file.coverage_limits(&first.source_profile);
        assert_eq!(limits["evidence_audit"]["detected_format"], format);
        assert_eq!(limits["evidence_audit"]["parser_version"], backend);
        if format == "docx" {
            assert!(file.excerpt.text.contains("Rust DOCX worker content"));
        }
    }
    let replay = run(&scanner);
    assert!(replay.stats.snapshot_hit);
    assert_eq!(replay.stats.parse_attempt_count, 0);
    assert_same_admission(&first, &replay);
    let cached = run(&fixture(
        temp.path(),
        json!({"total_deadline_ms": 60_000}),
        None,
    ));
    assert!(!cached.stats.snapshot_hit);
    assert_eq!(cached.stats.parse_cache_all_hit, Some(true));
    assert_eq!(cached.stats.parse_attempt_count, 0);
    assert_same_admission(&first, &cached);
}

#[test]
fn office_admission_rechecks_both_extensions_and_effective_timeouts_in_one_cache() {
    let temp = tempfile::tempdir().unwrap();
    let mut settings = json!({
        "allowed_extensions": [".docx", ".xls", ".pptx"],
        "file_timeout_by_extension": {".xls": 40, ".docx": 20, ".pptx": 40}
    });
    let scanner = fixture(temp.path(), settings.clone(), None);
    for name in ["same.pptx", "other.xls"] {
        fs::write(temp.path().join("input").join(name), WORD_SAMPLE).unwrap();
    }
    let first = run(&scanner);
    assert_eq!(first.status, EngineStatus::Ok, "{:?}", first.warnings);
    let check = |settings: &serde_json::Value| run(&fixture(temp.path(), settings.clone(), None));
    settings["file_timeout_by_extension"][".docx"] = json!(10);
    let changed = check(&settings);
    assert_eq!(changed.stats.parse_attempt_count, 2);
    assert_same_admission(&first, &changed);
    settings["file_timeout_by_extension"][".pdf"] = json!(1);
    assert_eq!(check(&settings).stats.parse_attempt_count, 0);
    for restricted in [
        json!({"allowed_extensions": [".xls", ".pptx"]}),
        json!({"ignored_patterns": ["*.docx"]}),
    ] {
        for _ in 0..2 {
            let denied = check(&restricted);
            assert_eq!(denied.files.len(), 2);
            assert!(!denied.stats.snapshot_hit);
            assert!(denied.files.iter().all(|file| {
                file.parse_status != ParseStatus::Success
                    && file.excerpt.text.is_empty()
                    && file.raw_sha256.is_none()
            }));
        }
    }
    assert!(check(&json!({"allowed_extensions": [".docx"]}))
        .files
        .is_empty());
    assert!(run(&scanner).stats.snapshot_hit);
}

#[test]
fn office_admission_prevents_legacy_and_non_office_bypass() {
    let temp = tempfile::tempdir().unwrap();
    let legacy = include_bytes!("../../../../tests/fixtures/worker_documents/legacy_sample.doc");
    let settings = json!({"allowed_extensions": [".doc", ".docx", ".xls"]});
    let scanner = fixture(temp.path(), settings.clone(), None);
    let input = temp.path().join("input");
    fs::write(input.join("legacy.xls"), legacy).unwrap();
    fs::write(input.join("modern.doc"), WORD_SAMPLE).unwrap();
    fs::write(input.join("text.docx"), b"plain text masquerading as Word").unwrap();
    fs::write(input.join("pdf.xls"), pdf(&[Some("private")])).unwrap();
    let denied = run(&scanner);
    assert_eq!(denied.files.len(), 4);
    assert!(denied.files.iter().all(|file| file.excerpt.text.is_empty()));
    let mut enabled = settings;
    enabled["legacy_office_enabled"] = json!(true);
    let admitted = run(&fixture(temp.path(), enabled.clone(), None));
    let files = by_path(&admitted);
    assert_eq!(files[0].parser_backend, "rust_legacy_office_v3");
    assert_eq!(files[1].parser_backend, "rust_office_oxide_v2");
    assert!(files[..2].iter().all(|file| file.raw_sha256.is_some()));
    assert!(files[2..].iter().all(|file| file.excerpt.text.is_empty()));
    enabled["allowed_extensions"] = json!([".xls"]);
    let restricted = run(&fixture(temp.path(), enabled, None));
    assert_eq!(restricted.files.len(), 2);
    assert!(restricted
        .files
        .iter()
        .all(|file| file.excerpt.text.is_empty()));
    assert!(run(&scanner)
        .files
        .iter()
        .all(|file| file.excerpt.text.is_empty()));
}

#[test]
fn office_admission_reports_actual_parser_on_damaged_xlsx_named_xls() {
    let mut workbook =
        include_bytes!("../../../daily_parsers/tests/office/fixtures/settlement.xlsx").to_vec();
    let relations = b"xl/_rels/workbook.xml.rels";
    let index = workbook
        .windows(relations.len())
        .rposition(|part| part == relations)
        .unwrap();
    workbook[index] = b'z';
    let temp = tempfile::tempdir().unwrap();
    let scanner = fixture(temp.path(), json!({}), None);
    fs::write(temp.path().join("input/broken.xls"), workbook).unwrap();
    for _ in 0..2 {
        let (scan, traces) = run_benchmark(&scanner);
        assert_eq!(traces[0].final_diagnostic.as_ref(), scan.warnings.first());
        let file = &scan.files[0];
        assert_eq!(file.parse_status, ParseStatus::Error);
        assert_eq!(
            file.parser_backend,
            ParserBackend::RustXlsxBoundedV2.as_str()
        );
        assert_eq!(file.worker_lane, WorkerLane::RustOfficeInProcess.as_str());
        assert_eq!(
            scan.warnings[0].backend.as_deref(),
            Some(file.parser_backend)
        );
        assert!(file.excerpt.text.is_empty());
        assert!(!scan.stats.snapshot_hit);
        assert_eq!(scan.stats.parse_attempt_count, 1);
    }
}

#[test]
fn expanded_file_budget_applies_to_cold_and_cached_excerpts() {
    let tmp = tempfile::tempdir().unwrap();
    let scanner = fixture(
        tmp.path(),
        json!({"text_max_chars":900_000, "direct_text_read_bytes":1_048_576,
            "total_max_chars":1_800_000,"context_max_chars":1_800_000}),
        None,
    );
    let source: String = (0..4100)
        .map(|i| format!("Item {i:03} {}\n", "source material ".repeat(13)))
        .collect();
    fs::write(tmp.path().join("input/large.txt"), source).unwrap();
    let cold = run(&scanner);
    let warm = run(&scanner);
    assert_same_admission(&cold, &warm);
    assert!((790_000..=800_000).contains(&cold.files[0].excerpt.chars));
    assert!(cold.files[0].parse_truncated);
    assert_eq!(warm.stats.parse_attempt_count, 0);
}

#[test]
fn office_admission_rejects_oversized_non_xlsx_under_an_xlsx_name() {
    let temp = tempfile::tempdir().unwrap();
    let scanner = fixture(temp.path(), json!({}), None);
    let archive = temp.path().join("input/oversized.xlsx");
    let binary = include_bytes!("../../../../tests/fixtures/worker_documents/legacy_sample.xls");
    fs::write(&archive, binary).unwrap();
    File::options()
        .write(true)
        .open(&archive)
        .unwrap()
        .set_len(51 * config::MIB)
        .unwrap();
    let (scan, traces) = run_benchmark(&scanner);
    assert!(traces[0].parse_attempted);
    assert_eq!(
        traces[0].diagnostic_code.as_deref(),
        Some(ErrorCode::FileTooLarge.as_str())
    );
    assert!(traces[0].final_diagnostic.is_none());
    assert!(scan.warnings.is_empty());
    let file = &scan.files[0];
    assert_eq!(file.reason, Some("file_size_policy"));
    assert_eq!(file.max_file_size_bytes, Some(50 * config::MIB));
    assert!(file.excerpt.text.is_empty());
    assert!(file.raw_sha256.is_none());
}

#[test]
fn office_admission_rejects_actual_legacy_even_if_the_outer_name_is_modern() {
    let temp = tempfile::tempdir().unwrap();
    let scanner = fixture(
        temp.path(),
        json!({"allowed_extensions": [".docx", ".pptx"], "legacy_office_enabled": true}),
        None,
    );
    for (name, data) in [
        (
            "old.docx",
            &include_bytes!("../../../../tests/fixtures/worker_documents/legacy_sample.ppt")[..],
        ),
        (
            "old.pptx",
            &include_bytes!("../../../../tests/fixtures/worker_documents/legacy_sample.doc")[..],
        ),
    ] {
        fs::write(temp.path().join("input").join(name), data).unwrap();
    }
    let result = run(&scanner);
    assert_eq!(result.files.len(), 2);
    assert!(result.files.iter().all(|file| file.excerpt.text.is_empty()));
}

#[test]
fn file_timeout_cache_reparses_only_affected_extensions() {
    let tmp = tempfile::tempdir().unwrap();
    let mut settings = json!({
        "max_workers": 1,
        "file_timeout_seconds": 30,
        "file_timeout_by_extension": {}
    });
    let scanner = fixture(tmp.path(), settings.clone(), None);
    fs::write(tmp.path().join("input/first.md"), "# First\nAmount 120.\n").unwrap();
    fs::write(tmp.path().join("input/second.txt"), "Amount 240.\n").unwrap();
    let cold = run(&scanner);
    assert_eq!(cold.status, EngineStatus::Ok, "{:?}", cold.warnings);
    assert_eq!(cold.stats.parse_attempt_count, 2);
    let check = |settings: &serde_json::Value, expected: &[&str], snapshot_hit: bool| {
        let (scan, observed) = run_benchmark(&fixture(tmp.path(), settings.clone(), None));
        assert_eq!(scan.status, EngineStatus::Ok, "{:?}", scan.warnings);
        assert_same_admission(&cold, &scan);
        assert_eq!(scan.stats.snapshot_hit, snapshot_hit, "{settings}");
        let attempted: Vec<_> = scan
            .files
            .iter()
            .zip(observed)
            .filter(|(_, trace)| trace.parse_attempted)
            .map(|(file, _)| file.extension.as_str())
            .collect();
        assert_eq!(attempted, expected, "{settings}");
        assert_eq!(scan.stats.parse_cache_all_hit, Some(expected.is_empty()));
    };
    check(&settings, &[], true);
    settings["file_timeout_by_extension"][".md"] = json!(10);
    check(&settings, &[".md"], false);
    settings["file_timeout_seconds"] = json!(20);
    check(&settings, &[".txt"], false);
    settings["max_workers"] = json!(4);
    check(&settings, &[], true);
    settings["file_timeout_by_extension"][".txt"] = json!(20);
    check(&settings, &[], false);
    settings["file_timeout_by_extension"][".csv"] = json!(5);
    check(&settings, &[], false);
    settings["total_deadline_ms"] = json!(60_000);
    check(&settings, &[], false);
}

fn single_candidate(scanner: &Scanner, name: &str, content: &[u8]) -> Candidate {
    let profile = &scanner.daily_profile;
    let request = discovery_request(&request(), profile, &scanner.work_dir).unwrap();
    fs::write(request.work_dir.join(name), content).unwrap();
    let found = discovery::discover_files_with_diagnostics(&request).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let root = request.work_dir.canonicalize().unwrap();
    let mut scheduler = Scheduler::new(&root, profile, deadline, &scanner.pdf_worker_path);
    ordered_files(found.files, &request.work_dir, &mut scheduler)
        .pop()
        .unwrap()
}

#[test]
fn validated_pdf_replies_share_extraction_but_not_native_classification() {
    use daily_parsers::{
        contract::{
            AuditTextBuilder, ClassifyResult, ContentUnitKind, ParseRequest, ParseResult,
            ParserLimits, PdfPageAudit, PdfPageObservation, SourceRange, SourceRangeUnit,
            WorkerDiagnostic, OCR_RANGE_LABEL,
        },
        pdf_wire::{InspectAndExtract, PdfNegativeKind, PdfResponse},
    };

    let tmp = tempfile::tempdir().unwrap();
    let scanner = fixture(tmp.path(), json!({}), None);
    let file = single_candidate(&scanner, "page.pdf", &pdf(&[None]));
    // 仅验证协议和结果映射。两种响应均由测试构造，不启动工作进程。
    let native = ParserLimits::Pdf {
        max_pages: 1,
        excerpt_max_chars: 100,
        selected_pages: Some(vec![1]),
    };
    for ocr in [false, true] {
        let limits = if ocr {
            ParserLimits::PdfImageOcr {
                max_pages: 1,
                excerpt_max_chars: 100,
                selected_pages: vec![1],
            }
        } else {
            native.clone()
        };
        let mut wire = InspectAndExtract::new(
            ParseRequest {
                file_path: file.file.path.clone(),
                file_type: ".pdf".into(),
                backend: PDF,
                remaining_timeout_ms: 1000,
                max_file_size_bytes: 1024 * 1024,
                expected_source_version: file.file.source_version.clone(),
                parser_limits: limits,
            },
            2,
            "pdf_text_presence_v2".into(),
            true,
        );
        let mut response = PdfResponse {
            classification: ClassifyResult {
                status: if ocr {
                    ClassifyStatus::NoTextInParseWindow
                } else {
                    ClassifyStatus::TextInParseWindow
                },
                page_count: Some(1),
                result_examined_pages: Some(1),
                diagnostic: None,
                page_audit: Some(PdfPageAudit {
                    policy_version: wire.policy_version.clone(),
                    checked_pages: vec![1],
                    observations: Some(vec![PdfPageObservation {
                        page: 1,
                        has_text: !ocr,
                        has_image: Some(ocr),
                    }]),
                }),
            },
            extraction: None,
            native_document_opens: 1,
            native_page_reads: 1,
        };
        let check = |request: &InspectAndExtract, reply: &PdfResponse| {
            request.validate().unwrap();
            reply.validate_for(request).unwrap();
            let (outcome, scan) =
                parse::interpret_pdf_response(&file, request.clone(), reply.clone(), 3);
            assert_eq!(scan.classification, reply.classification);
            assert_eq!(
                (
                    scan.requests,
                    scan.charged_pages,
                    scan.document_opens,
                    scan.page_reads
                ),
                (3, 2, 1, 1)
            );
            assert_eq!(scan.extraction_slot, request.extract && !ocr);
            outcome
        };
        let range = SourceRange::new(
            SourceRangeUnit::PdfPage,
            1,
            2,
            ocr.then(|| OCR_RANGE_LABEL.to_owned()),
        );
        let mut builder = AuditTextBuilder::new(100, "pdf");
        builder.read(range.clone());
        assert!(builder.push("材料", ContentUnitKind::Text, vec![range]));
        let (content, audit, truncated) = builder.finish();
        let result = ParseResult {
            file_path: file.file.path.clone(),
            file_type: ".pdf".into(),
            content,
            evidence_audit: Some(audit),
            parser_backend: PDF,
            worker_lane: PDF.lane(),
            truncated,
            duration_ms: 11,
            observed_source_version: file.file.source_version.clone(),
        };
        response.extraction = Some(Ok(result.clone()));
        assert!(matches!(check(&wire, &response), Outcome::Parsed {
            result: parsed, inspection_only: false, ..
        } if *parsed == result));

        let timeout = WorkerDiagnostic {
            error_code: "PARSER_TIMEOUT".into(),
            retryable: true,
            stage: "parse".into(),
            message: "timeout".into(),
            file_path: Some(file.file.path.clone()),
            backend: Some(PDF.as_str().into()),
        };
        response.extraction = Some(Err(timeout.clone()));
        assert!(matches!(check(&wire, &response), Outcome::Failed {
            status: ParseStatus::Timeout, diagnostic, ..
        } if diagnostic == timeout));

        wire.extract = false;
        response.extraction = None;
        if ocr {
            assert_eq!(response.negative_kind(), Some(PdfNegativeKind::NoText));
            assert!(
                matches!(check(&wire, &response), Outcome::Failed { diagnostic, .. }
                if diagnostic.error_code == ErrorCode::ParserInvalidPayload.as_str())
            );
            wire.parse.parser_limits = native.clone();
            assert!(matches!(
                check(&wire, &response),
                Outcome::Negative(PdfNegativeKind::NoText)
            ));
        } else {
            assert!(matches!(check(&wire, &response), Outcome::Parsed {
                result, inspection_only: true, ..
            } if result.content.is_empty() && result.observed_source_version == file.file.source_version));
        }
    }
}

// 仅注入已完成的处理结果。无需启用 OCR 或加载模型文件。
fn assembled_candidate(
    scanner: &Scanner,
    file: &Candidate,
    lookups: u64,
) -> (ScanResult, ScanBenchFile) {
    let profile = &scanner.daily_profile;
    let mut scheduler = Scheduler::new(
        Path::new(&scanner.work_dir),
        profile,
        Instant::now() + Duration::from_secs(5),
        &scanner.pdf_worker_path,
    );
    scheduler.lookup_count = lookups;
    let mut traces = Vec::new();
    let scan = evidence::assemble::<true>(
        evidence::Scan {
            files: std::slice::from_ref(file),
            observed_at: OBSERVED_AT,
            discovery: DiscoveryAudit::default(),
            scheduler: &scheduler,
            execution: &snapshot::ScanExecution {
                snapshot_hit: false,
                snapshot_ms: 0,
                parse_ms: 0,
                snapshot: None,
            },
        },
        &mut traces,
    );
    (scan, traces.pop().unwrap())
}

fn cached_image_observation() -> Box<parse::PdfScan> {
    Box::new(parse::PdfScan {
        classification: daily_parsers::contract::ClassifyResult {
            status: ClassifyStatus::NoTextInParseWindow,
            page_count: Some(1),
            result_examined_pages: Some(1),
            page_audit: None,
            diagnostic: None,
        },
        charged_pages: 2,
        extraction_slot: false,
        requests: 0,
        document_opens: 0,
        page_reads: 0,
    })
}

fn cached_image_candidate(scanner: &Scanner) -> Candidate {
    use daily_parsers::pdf_wire::PdfNegativeKind;
    let mut file = single_candidate(scanner, "image.pdf", &pdf(&[None]));
    file.completed = Some(Completed {
        reused: true,
        pdf: Some(cached_image_observation()),
        ..Completed::new(Outcome::Negative(PdfNegativeKind::NoText))
    });
    file
}

#[test]
fn cached_native_and_ocr_results_count_as_two_distinct_hits() {
    use daily_parsers::{contract::ParseResult, settings::OCR_BACKEND};
    let tmp = tempfile::tempdir().unwrap();
    let scanner = fixture(tmp.path(), json!({}), None);
    let mut file = cached_image_candidate(&scanner);
    let result = ParseResult {
        file_path: file.file.path.clone(),
        file_type: ".pdf".into(),
        content: "synthetic image text".into(),
        evidence_audit: None,
        parser_backend: PDF,
        worker_lane: PDF.lane(),
        truncated: false,
        duration_ms: 37,
        observed_source_version: file.file.source_version.clone(),
    };
    file.ocr = Some(Box::new(Completed {
        reused: true,
        pdf: Some(cached_image_observation()),
        ..Completed::new(Outcome::Parsed {
            result: Box::new(result),
            source_sha256: "ab".repeat(32),
            inspection_only: false,
        })
    }));
    let (scan, trace) = assembled_candidate(&scanner, &file, 2);
    assert_eq!(scan.stats.parse_cache_all_hit, Some(true));
    assert_eq!(scan.stats.classify_attempt_count, 0);
    assert_eq!(scan.stats.parse_attempt_count, 0);
    assert!(scan.warnings.is_empty());
    assert_eq!(trace.parse_duration_ms, 0);
    assert_eq!(trace.pdf_runtime.unwrap().requests, 0);
    assert_eq!(scan.files[0].parser_backend, OCR_BACKEND);
    assert!(scan.files[0].unverified);
    assert_eq!(scan.files[0].excerpt.text, "synthetic image text");
}

#[test]
fn cached_native_classification_survives_a_synthetic_ocr_timeout() {
    use daily_parsers::{contract::ClassifyResult, settings::OCR_BACKEND};
    let tmp = tempfile::tempdir().unwrap();
    let scanner = fixture(tmp.path(), json!({}), None);
    let mut file = cached_image_candidate(&scanner);
    let mut timeout = parse::failed(
        &file,
        ErrorCode::ParserTimeout,
        "PDF_OCR_TIMEOUT".into(),
        true,
    );
    if let Outcome::Failed { reason, .. } = &mut timeout {
        *reason = reason::OCR_TIMEOUT;
    }
    file.ocr = Some(Box::new(Completed {
        attempted: true,
        duration_ms: 17,
        pdf: Some(Box::new(parse::PdfScan {
            classification: ClassifyResult {
                status: ClassifyStatus::Unknown,
                page_count: None,
                result_examined_pages: None,
                page_audit: None,
                diagnostic: None,
            },
            charged_pages: 1,
            extraction_slot: false,
            requests: 1,
            document_opens: 0,
            page_reads: 0,
        })),
        ..Completed::new(timeout)
    }));
    let (scan, trace) = assembled_candidate(&scanner, &file, 2);
    assert_eq!(scan.status, EngineStatus::Partial);
    assert_eq!(scan.stats.parse_cache_all_hit, Some(false));
    assert_eq!(scan.stats.classify_attempt_count, 0);
    assert_eq!(scan.stats.parse_attempt_count, 1);
    assert!(trace.parse_attempted);
    assert_eq!(trace.parse_duration_ms, 17);
    assert_eq!(trace.final_diagnostic.as_ref(), scan.warnings.first());
    let runtime = trace.pdf_runtime.unwrap();
    assert_eq!(runtime.status, ClassifyStatus::NoTextInParseWindow);
    assert!(runtime.reused && !runtime.attempted);
    assert_eq!(runtime.requests, 1);
    let source = &scan.files[0];
    assert_eq!(source.pdf_charged_pages, Some(2));
    assert_eq!(source.parse_status, ParseStatus::Timeout);
    assert_eq!(source.parser_backend, OCR_BACKEND);
    assert_eq!(source.reason, Some(reason::OCR_TIMEOUT));
    assert_eq!(source.pdf_error_code, Some(ErrorCode::ParserTimeout));
    assert_eq!(source.ocr_tag.as_deref(), Some("PDF_OCR_TIMEOUT"));
}

#[test]
fn source_checks_fill_only_free_slots_in_order_after_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let scanner = fixture(tmp.path(), json!({"max_candidate_files":8}), None);
    let conditions =
        discovery_request(&request(), &scanner.daily_profile, &scanner.work_dir).unwrap();
    let work = &conditions.work_dir;
    for n in 0..16 {
        fs::write(work.join(format!("note{n:02}.md")), "abc").unwrap();
    }
    let mut found = discovery::discover_files_with_diagnostics(&conditions)
        .unwrap()
        .files;
    found.sort_by(|a, b| a.path.cmp(&b.path));
    assert_eq!(found.len(), 16);
    found[0].size_bytes = u64::MAX;
    for i in [2, 5, 11, 14] {
        found[i].file_identity.clear();
    }
    found.reverse();
    let root = work.canonicalize().unwrap();
    for workers in [1, 2, 4] {
        let mut profile = scanner.daily_profile.clone();
        profile.execution.max_workers = workers;
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut scheduler = Scheduler::new(&root, &profile, deadline, &scanner.pdf_worker_path);
        let records = ordered_files(found.clone(), work, &mut scheduler);
        let positions: Vec<_> = records
            .iter()
            .enumerate()
            .filter_map(|(i, f)| f.guard.is_some().then_some(i))
            .collect();
        assert_eq!(positions, [1, 3, 4, 6, 7, 8, 9, 10]);
        assert_eq!(
            records[0].result().outcome.reason(),
            Some("file_size_policy")
        );
        for index in [2, 5] {
            assert!(matches!(
                records[index].result().outcome,
                Outcome::Failed { .. }
            ));
        }
        for file in &records[11..] {
            assert_eq!(
                file.result().outcome.reason(),
                Some("semantic_file_quota_exhausted")
            );
        }
        let mut expired = Scheduler::new(&root, &profile, Instant::now(), &scanner.pdf_worker_path);
        let records = ordered_files(found.clone(), work, &mut expired);
        assert!(records.iter().all(|f| f.guard.is_none()));
        assert!(records[1..]
            .iter()
            .all(|f| matches!(f.result().outcome, Outcome::Failed { .. })));
    }
}

#[test]
fn file_timeout_cache_keeps_dispatch_deadline_local_to_each_attempt() {
    let tmp = tempfile::tempdir().unwrap();
    let scanner = fixture(tmp.path(), json!({}), None);
    let file = single_candidate(&scanner, "report.md", b"Amount 120.\n");
    let profile = &scanner.daily_profile;
    let root = &Path::new(&scanner.work_dir).canonicalize().unwrap();
    let attempt = |deadline| {
        let query = parse::query(&file, file.backend.unwrap(), profile, 0, None);
        let result = parse::run(&file, &query, root, profile, deadline, None);
        (query.key, result)
    };
    let (expired_key, expired) = attempt(Instant::now());
    assert_eq!(expired.outcome.reason(), Some("scan_deadline"));
    let (active_key, active) = attempt(Instant::now() + Duration::from_secs(10));
    assert_eq!(active.outcome.status(), ParseStatus::Success);
    assert_eq!(expired_key, active_key);
}

#[test]
fn file_timeout_cache_caps_only_ocr_within_pdf_queries() {
    use daily_parsers::contract::OCR_TIMEOUT_MS;

    let tmp = tempfile::tempdir().unwrap();
    let scanner = fixture(tmp.path(), json!({}), None);
    let file = single_candidate(&scanner, "image.pdf", &pdf(&[None]));
    let keys = |timeout_ms| {
        let mut profile = scanner.daily_profile.clone();
        profile
            .execution
            .file_timeout_by_extension_ms
            .insert(".pdf".into(), timeout_ms);
        let native = parse::query(&file, PDF, &profile, 1, Some("worker"));
        let inspection = parse::inspection_query(&native);
        let mut window = native.pdf_window.unwrap();
        window.selected_pages = Some(vec![1]);
        let ocr = parse::query_for_window(&file, PDF, &profile, Some(window), Some("worker"));
        (native.key, inspection.key, ocr.key)
    };
    let (native, inspection, ocr) = keys(OCR_TIMEOUT_MS);
    let (longer_native, longer_inspection, longer_ocr) = keys(OCR_TIMEOUT_MS + 1_000);
    let (_, _, shorter_ocr) = keys(OCR_TIMEOUT_MS - 1_000);
    assert_ne!(native, longer_native);
    assert_ne!(inspection, longer_inspection);
    assert_eq!(ocr, longer_ocr);
    assert_ne!(ocr, shorter_ocr);
}

#[test]
fn office_route_planning_matches_the_per_file_filter_and_v4_key() {
    let tmp = tempfile::tempdir().unwrap();
    let mut patterns: Vec<_> = (0..252).map(|i| format!("*.ignored{i}")).collect();
    patterns.extend(["*.PPTX", "blocked.docx", "财务[12].xlsx", "a?.docx"].map(str::to_owned));
    let mut extensions: Vec<_> = (0..250).map(|i| format!(".ext{i}")).collect();
    extensions.extend([".docx", ".xls", ".xlsx", ".pptx", ".doc", ".ppt"].map(str::to_owned));
    let scanner = fixture(
        tmp.path(),
        json!({
            "allowed_extensions": extensions, "ignored_patterns": patterns,
            "file_timeout_by_extension": {".docx": 5, ".xls": 10, ".xlsx": 20},
            "legacy_office_enabled": true
        }),
        None,
    );
    let profile = &scanner.daily_profile;
    let request = discovery_request(&request(), profile, &scanner.work_dir).unwrap();
    for name in ["blocked.xls", "财务1.xls", "a2.xls", "permitted.xls"] {
        fs::write(request.work_dir.join(name), WORD_SAMPLE).unwrap();
    }
    let found = discovery::discover_files_with_diagnostics(&request).unwrap();
    let root = request.work_dir.canonicalize().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut scheduler = Scheduler::new(&root, profile, deadline, &scanner.pdf_worker_path);
    let files = ordered_files(found.files, &request.work_dir, &mut scheduler);
    assert_eq!(files.len(), 4);
    for mut file in files {
        let backend = file.backend.unwrap();
        let key = parse::query(&file, backend, profile, 0, None).key;
        let reference: Vec<_> = profile
            .discovery
            .allowed_extensions
            .iter()
            .filter_map(|ext| {
                office_route(
                    profile,
                    Path::new(&file.file.path),
                    &file.file.extension,
                    ext,
                )
            })
            .collect();
        assert_eq!(
            serde_json::to_vec(&file.office_routes).unwrap(),
            serde_json::to_vec(&reference).unwrap()
        );
        file.office_routes = reference;
        assert_eq!(key, parse::query(&file, backend, profile, 0, None).key);
    }
    let scanned = run(&scanner);
    for file in &scanned.files {
        let denied = matches!(file.relative_path.as_str(), "blocked.xls" | "a2.xls");
        assert_eq!(file.excerpt.text.is_empty(), denied);
        assert_eq!(file.raw_sha256.is_none(), denied);
    }
    assert_same_admission(&scanned, &run(&scanner));
}

#[test]
fn constrained_workbook_gives_each_sheet_a_turn_before_more_totals() {
    use daily_parsers::contract::{
        AuditTextBuilder, ContentUnitKind, SourceRange, SourceRangeUnit,
    };
    let mut b = AuditTextBuilder::new(1_000, "xlsx");
    for (name, rows, width, kind) in [
        ("A", 2, 160, ContentUnitKind::Total),
        ("B", 1, 170, ContentUnitKind::TableRow),
    ] {
        assert!(b.push(name, ContentUnitKind::Heading, vec![]));
        for number in 1..=rows {
            let range = SourceRange::new(
                SourceRangeUnit::SheetRow,
                number,
                number + 1,
                Some(name.into()),
            );
            assert!(b.push(&"1".repeat(width), kind, vec![range]));
        }
    }
    let (content, audit, truncated) = b.finish();
    let item = allocation::ExcerptInput {
        relative_path: "sheet.xlsx",
        file_identity: "identity",
        extension: ".xlsx",
        content: &content,
        content_chars: content.chars().count(),
        evidence_audit: Some(&audit),
        size_bytes: content.len() as u64,
        truncated,
    };
    let excerpt = allocation::allocate_excerpts(&[item], 335, &[])
        .pop()
        .unwrap();
    assert!(excerpt.truncated);
    assert_eq!(
        excerpt.text,
        format!("A\n{}\nB\n{}", "1".repeat(160), "1".repeat(170))
    );
    excerpt.audit.unwrap().validate(&excerpt.text).unwrap();
}

#[test]
fn partial_log_csv_and_json_report_exact_unread_bytes_even_on_reuse() {
    use daily_parsers::contract::SourceRangeUnit;
    let dir = tempfile::tempdir().unwrap();
    let scanner = fixture(
        dir.path(),
        json!({
            "allowed_extensions":[".log",".csv",".json"],
            "direct_text_read_bytes":128, "log_tail_read_bytes":128
        }),
        None,
    );
    for (name, data) in [
        ("app.log", "line-1234\n".repeat(100)),
        (
            "rows.csv",
            "code,amount\n".to_string() + &"x,1\n".repeat(247),
        ),
        ("data.json", "[1234567]\n".repeat(100)),
    ] {
        assert_eq!(data.len(), 1000);
        fs::write(dir.path().join("input").join(name), data).unwrap();
    }
    for _ in 0..2 {
        let scan = run(&scanner);
        assert_eq!(scan.files.len(), 3);
        for file in scan.files {
            let read = file
                .excerpt
                .read_ranges
                .as_ref()
                .unwrap()
                .iter()
                .find(|r| r.unit == SourceRangeUnit::Byte)
                .unwrap();
            let missing = if file.extension == ".log" {
                (0, read.start)
            } else {
                (read.end, 1000)
            };
            assert!(missing.0 < missing.1);
            assert!(
                file.excerpt
                    .omitted_ranges
                    .iter()
                    .any(|r| r.unit == SourceRangeUnit::Byte
                        && r.label.as_deref() == Some("unread")
                        && (r.start, r.end) == missing),
                "{}: {:?}",
                file.relative_path,
                file.excerpt.omitted_ranges
            );
        }
    }
}

#[test]
fn allocation_deduplicates_exact_ranges_in_first_seen_order_across_omissions() {
    use daily_parsers::contract::{
        ContentUnit, ContentUnitKind, ParsedContentAudit, SourceRange, SourceRangeUnit,
    };
    let row = SourceRange::new(SourceRangeUnit::SheetRow, 3, 4, Some("first".into()));
    let mut column = row.clone();
    column.column_start = Some(2);
    column.column_end = Some(3);
    let mut other = row.clone();
    other.label = Some("second".into());
    let mut table = row.clone();
    table.unit = SourceRangeUnit::TableRow;
    let mut earlier = row.clone();
    earlier.start = 1;
    let units = vec![
        ContentUnit {
            unit_id: "u1".into(),
            kind: ContentUnitKind::Total,
            text_start: 0,
            text_end: 2,
            ranges: vec![row.clone(), column.clone(), row.clone()],
        },
        ContentUnit {
            unit_id: "u2".into(),
            kind: ContentUnitKind::TableRow,
            text_start: 3,
            text_end: 5,
            ranges: vec![
                column.clone(),
                other.clone(),
                earlier.clone(),
                table.clone(),
                other.clone(),
            ],
        },
    ];
    let audit = ParsedContentAudit {
        content_units: Some(units),
        usable_chars: Some(4),
        ..Default::default()
    };
    let text = "总额\n42";
    audit.validate(text).unwrap();
    let item = allocation::ExcerptInput {
        relative_path: "sheet.xlsx",
        file_identity: "identity",
        extension: ".xlsx",
        content: text,
        content_chars: 5,
        evidence_audit: Some(&audit),
        size_bytes: text.len() as u64,
        truncated: false,
    };
    let allocate = |limit| {
        allocation::allocate_excerpts(std::slice::from_ref(&item), limit, &[])
            .pop()
            .unwrap()
    };
    let full = allocate(5);
    let partial = allocate(2);
    assert_eq!(partial.text, "总额");
    assert!(partial.truncated);
    assert_eq!(partial.ranges, Some(vec![row.clone(), column.clone()]));
    assert_eq!(
        partial.omitted_ranges,
        [other.clone(), earlier.clone(), table.clone()]
    );
    assert_eq!(full.ranges, Some(vec![row, column, other, earlier, table]));
    assert!(full.omitted_ranges.is_empty());
}

#[cfg(windows)]
fn exclusive_read(path: &Path) -> File {
    use std::os::windows::fs::OpenOptionsExt;
    File::options().read(true).share_mode(0).open(path).unwrap()
}

#[cfg(windows)]
#[test]
fn byte_range_locks_reject_both_cache_paths_without_disturbing_the_owner() {
    use std::os::windows::{fs::FileExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        LockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;
    let tmp = tempfile::tempdir().unwrap();
    let scanner = fixture(tmp.path(), json!({}), None);
    let cache_only = fixture(tmp.path(), json!({"total_deadline_ms": 80_000}), None);
    let path = tmp.path().join("input/ledger.md");
    fs::write(&path, "Synthetic ledger 120 CNY").unwrap();
    let first = run(&scanner);
    let owner = File::options().read(true).write(true).open(&path).unwrap();
    let reader = File::open(&path).unwrap();
    let mut at = OVERLAPPED::default();
    at.Anonymous.Anonymous.Offset = 12;
    assert_ne!(
        unsafe {
            LockFileEx(
                owner.as_raw_handle(),
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                1,
                0,
                &mut at,
            )
        },
        0
    );
    for scan in [&scanner, &cache_only] {
        assert!(reader.seek_read(&mut [0], 0).is_ok());
        assert!(reader.seek_read(&mut [0], 12).is_err());
        let denied = run(scan);
        assert_eq!(denied.files[0].reason, Some("source_guard_unavailable"));
        assert!(denied.files[0].excerpt.text.is_empty() && denied.files[0].raw_sha256.is_none());
        assert!(!denied.stats.snapshot_hit);
        assert!(reader.seek_read(&mut [0], 12).is_err());
    }
    drop(owner);
    reader.try_lock_shared().unwrap();
    let restored = run(&scanner);
    assert!(restored.stats.snapshot_hit);
    assert_same_admission(&first, &restored);
    drop(reader);
    File::open(&path).unwrap().try_lock().unwrap();
}

#[cfg(windows)]
#[test]
fn refused_cache_read_does_not_refresh_the_entry_or_its_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    let scanner = fixture(tmp.path(), json!({}), None);
    let path = tmp.path().join("input/held.md");
    fs::write(&path, "locked").unwrap();
    fs::write(tmp.path().join("input/ok.md"), "readable").unwrap();
    run(&scanner);
    let db = rusqlite::Connection::open(scanner.cache_dir.join(cache::CACHE_FILENAME)).unwrap();
    db.execute_batch(
        "UPDATE parse_cache SET last_access_day=1; UPDATE scan_snapshots SET last_access_day=1",
    )
    .unwrap();
    let _owner = exclusive_read(&path);
    let denied = run(&scanner);
    assert_eq!(denied.files[0].reason, Some("source_guard_unavailable"));
    assert!(!denied.files[1].excerpt.text.is_empty());
    let day = |sql| db.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();
    assert_eq!(day("SELECT last_access_day FROM scan_snapshots"), 1);
    assert_eq!(
        day("SELECT count(*) FROM parse_cache WHERE last_access_day=1"),
        1
    );
    assert_eq!(
        day("SELECT count(*) FROM parse_cache WHERE last_access_day>1"),
        1
    );
}

#[test]
#[cfg(windows)]
fn cached_results_require_read_access_even_when_attributes_are_visible() {
    let tmp = tempfile::tempdir().unwrap();
    let scanner = fixture(tmp.path(), json!({}), None);
    let path = tmp.path().join("input/ledger.md");
    fs::write(&path, "Synthetic ledger 120 CNY").unwrap();
    let first = run(&scanner);
    assert!(run(&scanner).stats.snapshot_hit);
    let hold = exclusive_read(&path);
    assert!(File::open(&path).is_err());
    for scanner in [
        &scanner,
        &fixture(tmp.path(), json!({"total_deadline_ms":80_000}), None),
    ] {
        let denied = run(scanner);
        assert!(!denied.stats.snapshot_hit);
        assert_eq!(denied.files.len(), 1);
        let file = &denied.files[0];
        assert_eq!(file.reason, Some("source_guard_unavailable"));
        assert!(file.raw_sha256.is_none() && file.excerpt.text.is_empty());
        assert_eq!(
            denied.warnings[0].error_code,
            ErrorCode::SourceGuardUnavailable
        );
    }
    drop(hold);
    let restored = run(&scanner);
    assert!(restored.stats.snapshot_hit);
    assert_same_admission(&first, &restored);
}

#[test]
fn incomplete_snapshot_keeps_only_verified_rows_and_rechecks_replaced_files() {
    let tmp = tempfile::tempdir().unwrap();
    let scanner = fixture(tmp.path(), json!({"max_candidate_files":2}), None);
    let profile = &scanner.daily_profile;
    let discovery = discovery_request(&request(), profile, &scanner.work_dir).unwrap();
    let root = &discovery.work_dir;
    for name in ["a.md", "b.md", "c.md"] {
        fs::write(root.join(name), "Original amount 450").unwrap();
    }
    let cold = run(&scanner);
    let hot = run(&scanner);
    assert!(hot.stats.snapshot_hit);
    assert_same_admission(&cold, &hot);
    let deadline = Instant::now() + Duration::from_secs(10);
    let found = discovery::discover_files_with_diagnostics(&discovery).unwrap();
    let resolved = root.canonicalize().unwrap();
    let mut scheduler = Scheduler::new(&resolved, profile, deadline, &scanner.pdf_worker_path);
    let mut files = ordered_files(found.files, root, &mut scheduler);
    let key = snapshot_key(&discovery, profile, &files, None).unwrap();
    let sql = rusqlite::Connection::open(scanner.cache_dir.join(cache::CACHE_FILENAME)).unwrap();
    assert_eq!(
        sql.execute(
            "UPDATE parse_cache SET record_sha256='bad' WHERE file_id=?1",
            [&files[1].file.file_identity]
        )
        .unwrap(),
        1
    );
    drop(sql);
    let mut cache = ScanCache::open(&scanner.cache_dir, deadline).unwrap();
    assert!(scheduler
        .restore_snapshot(&mut files, &mut cache, &key, None)
        .unwrap()
        .is_none());
    assert_eq!(scheduler.hits.len(), 1);
    assert!(files[..2].iter().all(|file| file.completed.is_none()));
    assert_eq!(scheduler.lookup_count, 0);
    assert!(scheduler.rounds.is_empty());
    fs::write(root.join("a.md"), "Replacement amount 25").unwrap();
    scheduler.scan(&mut files, &mut cache, None).unwrap();
    assert_eq!(
        files[0].result().outcome.reason(),
        Some("source_version_changed")
    );
    assert!(!files[0].result().reused);
    assert!(files[1].result().attempted);
    assert_eq!(scheduler.hits.len(), 0);
    assert_eq!(
        files[2].result().outcome.reason(),
        Some("semantic_file_quota_exhausted")
    );
    assert_eq!(scheduler.lookup_count, 2);
}

#[cfg(any(windows, unix))]
#[test]
fn discovery_gaps_disable_snapshot_reads_and_writes_but_keep_verified_file_hits() {
    let tmp = tempfile::tempdir().unwrap();
    let scanner = fixture(tmp.path(), json!({"max_workers": 1}), None);
    let input = tmp.path().join("input");
    fs::write(input.join("first.md"), "old text").unwrap();
    assert_eq!(run(&scanner).stats.parse_attempt_count, 1);
    assert!(run(&scanner).stats.snapshot_hit);
    let db = rusqlite::Connection::open(scanner.cache_dir.join(cache::CACHE_FILENAME)).unwrap();
    let count = || {
        db.query_row("SELECT count(*) FROM scan_snapshots", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap()
    };
    let outside = tmp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let link = input.join("redirect");
    crate::test_redirect::link_directory(&outside, &link);
    let partial = run(&scanner);
    assert_eq!(partial.status, EngineStatus::Partial);
    assert!(partial
        .warnings
        .iter()
        .any(|warning| warning.error_code == ErrorCode::DiscoveryEntryUnreadable));
    assert!(!partial.stats.snapshot_hit);
    assert_eq!(partial.stats.parse_cache_all_hit, Some(true));
    assert_eq!(partial.stats.parse_attempt_count, 0);
    fs::write(input.join("second.md"), "new text").unwrap();
    let changed = run(&scanner);
    assert!(!changed.stats.snapshot_hit);
    assert_eq!(changed.stats.parse_attempt_count, 1);
    assert_eq!(count(), 1);

    fs::rename(link, tmp.path().join("no-longer-scanned")).unwrap();
    let all_hits = run(&scanner);
    assert!(all_hits.warnings.is_empty());
    assert!(!all_hits.stats.snapshot_hit);
    assert_eq!(all_hits.stats.parse_cache_all_hit, Some(true));
    assert_eq!(count(), 1);
    fs::write(input.join("third.md"), "one more").unwrap();
    assert_eq!(run(&scanner).stats.parse_attempt_count, 1);
    assert_eq!(count(), 2);
    assert!(run(&scanner).stats.snapshot_hit);
}

#[test]
fn verified_snapshot_bypasses_scheduler_until_a_reference_is_corrupt() {
    let tmp = tempfile::tempdir().unwrap();
    let scanner = fixture(
        tmp.path(),
        json!({"max_workers": 2, "total_max_chars":180_000}),
        None,
    );
    fs::write(tmp.path().join("input/first.md"), "# First\nAmount 120.\n").unwrap();
    fs::write(
        tmp.path().join("input/second.md"),
        "# Second\nAmount 240.\n",
    )
    .unwrap();
    let scans = || scheduler::SCAN_CALLS.with(std::cell::Cell::get);
    let before = scans();
    let cold = run(&scanner);
    assert_eq!(scans(), before + 1);
    assert_eq!(cold.stats.parse_attempt_count, 2);
    assert_eq!(cold.stats.parse_cache_lookup_count, 2);
    assert_eq!(cold.stats.parse_cache_all_hit, Some(false));

    let connection =
        rusqlite::Connection::open(scanner.cache_dir.join(cache::CACHE_FILENAME)).unwrap();
    let (key, manifest, refs): (String, Vec<u8>, String) = connection
        .query_row(
            "SELECT snapshot_key, manifest, refs FROM scan_snapshots",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    let bound: serde_json::Value = serde_json::from_str(&refs).unwrap();
    // The v2.0 writer used the first eight bytes of the request UUID's SHA-256 as a u64.
    let request_hash = sha256_hex(b"e6ecffdc-4aec-4872-a8bc-f376da969901");
    let origin = u64::from_str_radix(&request_hash[..16], 16).unwrap();
    let mut legacy = origin.to_le_bytes().to_vec();
    let tuple = json!([
        "scan_snapshot_v4",
        96,
        8,
        80,
        180_000,
        [],
        [
            [
                "first.md",
                "success",
                null,
                bound[0]["reference"]["key"],
                null
            ],
            [
                "second.md",
                "success",
                null,
                bound[1]["reference"]["key"],
                null
            ],
        ]
    ]);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&manifest[8..]).unwrap(),
        tuple
    );
    serde_json::to_writer(&mut legacy, &tuple).unwrap();
    let mut signed = b"scan-cache-v4\0snapshot".to_vec();
    for piece in [key.as_bytes(), legacy.as_slice(), refs.as_bytes()] {
        signed.extend_from_slice(&(piece.len() as u64).to_le_bytes());
        signed.extend_from_slice(piece);
    }
    assert_eq!(
        connection
            .execute(
                "UPDATE scan_snapshots SET manifest=?1, record_sha256=?2 WHERE snapshot_key=?3",
                rusqlite::params![legacy, sha256_hex(&signed), key],
            )
            .unwrap(),
        1
    );
    drop(connection);

    let warm = run(&scanner);
    assert_eq!(scans(), before + 1);
    assert!(warm.stats.snapshot_hit);
    assert_eq!(warm.stats.parse_ms, 0);
    assert_eq!(warm.stats.parse_attempt_count, 0);
    assert_eq!(warm.stats.parse_cache_lookup_count, 2);
    assert_eq!(warm.stats.parse_cache_all_hit, Some(true));
    assert_same_admission(&warm, &cold);

    let connection =
        rusqlite::Connection::open(scanner.cache_dir.join(cache::CACHE_FILENAME)).unwrap();
    assert_eq!(connection.execute(
        "UPDATE parse_cache SET record_sha256='corrupt' WHERE file_id=(SELECT min(file_id) FROM parse_cache)",
        [],
    ).unwrap(), 1);
    drop(connection);

    let recovered = run(&scanner);
    assert_eq!(scans(), before + 2);
    assert!(!recovered.stats.snapshot_hit);
    assert_eq!(recovered.stats.parse_attempt_count, 1);
    assert_eq!(recovered.stats.parse_cache_lookup_count, 2);
    assert_same_admission(&recovered, &cold);
    assert!(run(&scanner).stats.snapshot_hit);
    assert_eq!(scans(), before + 2);
}

#[test]
fn same_size_and_mtime_replacement_invalidates_cached_content() {
    let tmp = tempfile::tempdir().unwrap();
    let scanner = fixture(tmp.path(), json!({"max_workers":1}), None);
    let path = tmp.path().join("input/report.md");
    fs::write(&path, "# Old\nAmount is 200.\n").unwrap();
    let time = fs::metadata(&path).unwrap().modified().unwrap();
    let first = run(&scanner);
    fs::rename(&path, tmp.path().join("old.md")).unwrap();
    let mut replaced = File::create_new(path).unwrap();
    replaced.write_all(b"# New\nAmount is 450.\n").unwrap();
    replaced
        .set_times(FileTimes::new().set_modified(time))
        .unwrap();
    drop(replaced);
    let changed = run(&scanner);
    assert_ne!(first.files[0].raw_sha256, changed.files[0].raw_sha256);
    assert_eq!(
        changed.files[0].modified_at_utc,
        first.files[0].modified_at_utc
    );
    assert!(changed.files[0].excerpt.text.contains("450"));
    assert_eq!(changed.stats.parse_attempt_count, 1);
}

#[test]
fn undispatched_pdfs_return_their_window_with_and_without_cached_results() {
    use daily_parsers::contract::{PdfPageAudit, PdfPageObservation};
    for (warm, change, workers) in [
        (true, true, 1),
        (false, true, 1),
        (false, true, 2),
        (false, false, 1),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let scanner = fixture(
            tmp.path(),
            json!({"max_workers":workers,"pdf_max_pages":2,
            "max_total_pdf_classification_pages":2}),
            None,
        );
        let profile = &scanner.daily_profile;
        let request = discovery_request(&request(), profile, &scanner.work_dir).unwrap();
        let root = &request.work_dir;
        for path in ["01.pdf", "02.pdf", "03.md"] {
            fs::write(root.join(path), "synthetic").unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        let found = discovery::discover_files_with_diagnostics(&request).unwrap();
        let resolved = root.canonicalize().unwrap();
        let mut scheduler = Scheduler::new(&resolved, profile, deadline, &scanner.pdf_worker_path);
        let mut files = ordered_files(found.files, root, &mut scheduler);
        let mut batch = CacheBatch::default();
        for file in files[..2].iter().skip(usize::from(!warm)) {
            let query = parse::query(file, PDF, profile, 2, Some("synthetic"));
            let pages = PdfPageAudit {
                policy_version: profile.parse.pdf.selection_policy_version.clone(),
                checked_pages: vec![1],
                observations: Some(vec![PdfPageObservation {
                    page: 1,
                    has_text: false,
                    has_image: None,
                }]),
            };
            batch.negatives.push(CachedNegative {
                query,
                evidence: cache::PdfNegative::NoText(cache::PdfObservation {
                    page_count: 1,
                    pages,
                }),
            });
        }
        ScanCache::open(&scanner.cache_dir, deadline)
            .unwrap()
            .commit(batch)
            .unwrap();
        if change {
            fs::write(root.join("01.pdf"), "changed before dispatch").unwrap();
        }
        let mut cache = ScanCache::open(&scanner.cache_dir, deadline).unwrap();
        scheduler
            .scan(&mut files, &mut cache, Some("synthetic"))
            .unwrap();
        assert_eq!(
            files[0].result().outcome.reason(),
            Some(if change {
                "source_version_changed"
            } else {
                "parser_start_failed"
            })
        );
        assert!(files[0].result().pdf.is_none() && !files[0].result().attempted);
        assert_eq!(scheduler.hits.len(), 1);
        assert_eq!(
            files[1].result().outcome.reason(),
            Some("pdf_window_no_text"),
            "warm={warm}, change={change}, workers={workers}"
        );
        assert!(files[1].result().reused);
        assert_eq!(scheduler.pages_refunded, 3);
        assert_eq!(scheduler.rounds[0].classification_pages_held, 2);
    }
}

// 保留独立验收时指定的完整路径。Windows 常规测试与进程控制测试使用同一构建目录。
fn scan_test_worker() -> PathBuf {
    std::env::var_os("AI_DAILY_TEST_PDF_WORKER")
        .map(PathBuf::from)
        .unwrap_or_else(worker_path::pdf_worker)
}

#[test]
fn pdf_identity_failure_only_marks_pending_pdfs_and_respects_zero_page_budget() {
    for pages in [0, 4] {
        let tmp = tempfile::tempdir().unwrap();
        let scanner = fixture(
            tmp.path(),
            json!({
                "max_workers": 1, "max_file_size_mb": 1,
                "max_total_pdf_classification_pages": pages,
            }),
            None,
        );
        let root = tmp.path().join("input");
        fs::write(root.join("a.pdf"), b"placeholder").unwrap();
        fs::write(root.join("b.pdf"), b"placeholder").unwrap();
        File::create_new(root.join("large.pdf"))
            .unwrap()
            .set_len(config::MIB + 1)
            .unwrap();
        fs::write(root.join("note.md"), "available text").unwrap();
        let (scan, _) = run_benchmark(&scanner);
        let files = by_path(&scan);
        assert_eq!(files.len(), 4);
        assert_eq!(files[2].reason, Some(reason::FILE_SIZE_POLICY));
        assert!(files[3].excerpt.text.contains("available text"));
        assert_eq!(scan.stats.parse_attempt_count, 1);
        assert_eq!(scan.stats.classify_attempt_count, 0);
        if pages == 0 {
            assert!(scan.warnings.is_empty());
            assert!(files[..2]
                .iter()
                .all(|f| f.reason == Some(reason::PDF_PAGE_LIMIT)));
        } else {
            assert_eq!(scan.warnings.len(), 2);
            assert!(scan.warnings.iter().all(|entry| {
                entry.error_code == ErrorCode::ParserStartFailed
                    && entry.retryable
                    && entry.message.starts_with("SCANNER_PDF_IDENTITY_FAILED:")
            }));
            assert!(files[..2]
                .iter()
                .all(|f| f.reason == Some("parser_start_failed")));
        }
        // 自检必须核对配套文件，即使这次扫描的页预算为零。
        assert_eq!(
            scanner.doctor().unwrap_err().code,
            "SCANNER_PDF_IDENTITY_FAILED"
        );
    }
}

#[test]
#[cfg_attr(
    not(windows),
    ignore = "requires the pinned PDFium next to the matching worker"
)]
fn pdf_identity_verifies_both_files_and_preserves_the_cache_key_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let worker = tmp.path().join("fixture-worker");
    let dll = tmp.path().join("pdfium.dll");
    fs::copy(scan_test_worker().with_file_name("pdfium.dll"), &dll).unwrap();
    let mut cached = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    // 只验证身份，不启动临时文件。不同长度也能在低精度时间戳的卷上触发重新验证。
    for bytes in [b"old".as_slice(), b"replacement".as_slice()] {
        fs::write(&worker, bytes).unwrap();
        let expected = sha256_hex(
            &serde_json::to_vec(&(
                sha256_hex(bytes),
                daily_parsers::pdf_wire::pinned_pdfium_sha256(),
            ))
            .unwrap(),
        );
        for _ in 0..2 {
            assert_eq!(
                verify_pdf_identity(&worker, &mut cached, deadline).unwrap(),
                expected
            );
        }
    }
    let expired = verify_pdf_identity(&worker, &mut cached, Instant::now()).unwrap_err();
    assert_eq!(expired.code, "IO_FAILED");
    fs::write(&dll, b"unverified DLL").unwrap();
    let mismatch = verify_pdf_identity(&worker, &mut cached, deadline).unwrap_err();
    assert_eq!(mismatch.code, "SCANNER_PDF_IDENTITY_FAILED");
    assert!(mismatch.message.contains("PDFIUM_VERSION_MISMATCH"));
}

#[cfg(windows)]
#[test]
fn real_pdf_reservations_refund_only_before_dispatch_on_access_denial() {
    let worker = scan_test_worker();
    let tmp = tempfile::tempdir().unwrap();
    let scanner = fixture(
        tmp.path(),
        json!({"max_workers":1, "pdf_max_pages":2, "max_total_pdf_classification_pages":2}),
        Some(&worker),
    );
    let first = tmp.path().join("input/01.pdf");
    fs::write(&first, pdf(&[None])).unwrap();
    fs::write(tmp.path().join("input/02.pdf"), pdf(&[Some("Amount 450")])).unwrap();
    let held = exclusive_read(&first);
    let (cold, observed) = run_benchmark(&scanner);
    let sent = observed[0].pdf_runtime.as_ref().unwrap();
    assert_eq!((sent.requests, sent.status), (1, ClassifyStatus::Unknown));
    assert_eq!(cold.stats.refunded_classification_pages, 0);
    assert_eq!(
        cold.files[1].reason,
        Some("pdf_classification_page_quota_exhausted")
    );
    drop(held);

    let baseline = run(&scanner);
    assert!(baseline.files[1].excerpt.text.contains("Amount 450"));
    assert!(run(&scanner).stats.snapshot_hit);
    let held = exclusive_read(&first);
    for requests in [1, 0] {
        let (scan, observed) = run_benchmark(&scanner);
        assert!(!scan.stats.snapshot_hit);
        assert_eq!(scan.files[0].reason, Some("source_guard_unavailable"));
        assert!(observed[0].pdf_runtime.is_none());
        assert_eq!(scan.files[1].reason, None);
        assert!(scan.files[1].excerpt.text.contains("Amount 450"));
        assert_eq!(scan.stats.refill_rounds[0].classification_pages_held, 2);
        assert_eq!(scan.stats.refunded_classification_pages, 3);
        assert_eq!(observed[1].pdf_runtime.as_ref().unwrap().requests, requests);
    }
    drop(held);
    let restored = run(&scanner);
    assert!(restored.stats.snapshot_hit);
    assert_same_admission(&baseline, &restored);
}

#[test]
#[cfg_attr(not(windows), ignore = "requires a matching PDF worker and PDFium")]
fn real_pdf_mixed_scan_refreshes_hits_without_rewriting_cached_results() {
    let tmp = tempfile::tempdir().unwrap();
    let worker = scan_test_worker();
    let scanner = fixture(tmp.path(), json!({"max_workers": 1}), Some(&worker));
    let root = tmp.path().join("input");
    fs::write(root.join("old.md"), "Existing content 12").unwrap();
    fs::write(root.join("blank.pdf"), pdf(&[None])).unwrap();
    let cold = run(&scanner);
    assert_eq!(cold.stats.parse_attempt_count, 1);
    assert_eq!(cold.stats.classify_attempt_count, 1);
    let db = rusqlite::Connection::open(scanner.cache_dir.join(cache::CACHE_FILENAME)).unwrap();
    // 写入时刻和访问日采用不同标记，命中只能刷新访问日，不能覆盖已有解析和负结果。
    for table in ["parse_cache", "pdf_negative_cache"] {
        assert_eq!(
            db.execute(
                &format!("UPDATE {table} SET written_at_ms=1, last_access_day=1"),
                []
            )
            .unwrap(),
            1
        );
    }
    fs::write(root.join("new.md"), "New content 34").unwrap();
    let (mixed, observed) = run_benchmark(&scanner);
    assert!(!mixed.stats.snapshot_hit);
    assert_eq!(mixed.stats.parse_attempt_count, 1);
    assert_eq!(mixed.stats.classify_attempt_count, 0);
    assert!(pdf_runtime(&observed).any(|pdf| pdf.reused && pdf.requests == 0));
    for (table, total) in [("parse_cache", 2), ("pdf_negative_cache", 1)] {
        let sql =
            format!("SELECT count(*), sum(written_at_ms=1), min(last_access_day)>1 FROM {table}");
        let actual: (i64, i64, bool) = db.query_row(&sql, [], |row| row.try_into()).unwrap();
        assert_eq!(actual, (total, 1, true), "{table}");
    }
    let replay = run(&scanner);
    assert!(replay.stats.snapshot_hit);
    assert_same_admission(&mixed, &replay);
}

#[test]
#[cfg_attr(not(windows), ignore = "requires a matching PDF worker and PDFium")]
fn invalid_v4_snapshot_rolls_back_pdf_pages_extractions_and_ordered_references() {
    let worker = scan_test_worker();
    let tmp = tempfile::tempdir().unwrap();
    let scanner = fixture(
        tmp.path(),
        json!({
            "max_workers":1, "max_candidate_files":3, "pdf_max_pages":2,
            "max_total_pdf_classification_pages":5, "max_pdf_text_extractions":1
        }),
        Some(&worker),
    );
    let work = tmp.path().join("input");
    fs::write(work.join("01.pdf"), pdf(&[None])).unwrap();
    fs::write(work.join("02.pdf"), pdf(&[None, Some("Amount 450")])).unwrap();
    fs::write(work.join("03.pdf"), pdf(&[Some("Amount 900")])).unwrap();
    fs::write(work.join("04.md"), "Omitted by quota").unwrap();
    let cold = run(&scanner);
    assert_eq!(cold.stats.refill_rounds.len(), 1);
    assert_eq!(cold.files[3].reason, Some("semantic_file_quota_exhausted"));
    assert!(run(&scanner).stats.snapshot_hit);
    let db = rusqlite::Connection::open(scanner.cache_dir.join(cache::CACHE_FILENAME)).unwrap();
    let (key, bytes, refs): (String, Vec<u8>, String) = db
        .query_row(
            "SELECT snapshot_key,manifest,refs FROM scan_snapshots",
            [],
            |row| row.try_into(),
        )
        .unwrap();
    for case in ["refund", "extraction", "references", "extra_ocr", "valid"] {
        let mut manifest: serde_json::Value = serde_json::from_slice(&bytes[8..]).unwrap();
        let mut bound: serde_json::Value = serde_json::from_str(&refs).unwrap();
        match case {
            "refund" => manifest[5][0]["refunded_classification_pages"] = json!(99),
            "extraction" => manifest[6][2][4][1] = json!(true),
            "references" => bound.as_array_mut().unwrap().swap(0, 1),
            "extra_ocr" => {
                let rows = manifest[6].as_array_mut().unwrap();
                rows.push(rows.last().unwrap().clone());
            }
            _ => {}
        }
        let mut encoded = bytes[..8].to_vec();
        serde_json::to_writer(&mut encoded, &manifest).unwrap();
        let refs = serde_json::to_string(&bound).unwrap();
        let mut signed = b"scan-cache-v4\0snapshot".to_vec();
        for part in [key.as_bytes(), encoded.as_slice(), refs.as_bytes()] {
            signed.extend_from_slice(&(part.len() as u64).to_le_bytes());
            signed.extend_from_slice(part);
        }
        assert_eq!(
            db.execute(
                "UPDATE scan_snapshots SET manifest=?1,refs=?2,record_sha256=?3",
                rusqlite::params![encoded, refs, sha256_hex(&signed)]
            )
            .unwrap(),
            1
        );
        let (result, observed) = run_benchmark(&scanner);
        assert_eq!(result.stats.snapshot_hit, case == "valid", "{case}");
        assert_eq!(result.stats.parse_cache_all_hit, Some(true));
        assert_eq!(
            result.stats.parse_cache_lookup_count,
            cold.stats.parse_cache_lookup_count
        );
        assert_eq!(result.stats.refill_rounds, cold.stats.refill_rounds);
        assert_eq!(
            result.stats.refunded_classification_pages,
            cold.stats.refunded_classification_pages
        );
        assert!(pdf_runtime(&observed).all(|pdf| pdf.requests == 0 && pdf.reused));
        assert_same_admission(&cold, &result);
    }
}

#[test]
#[cfg_attr(not(windows), ignore = "requires a matching PDF worker and PDFium")]
fn real_pdf_reservations_refill_in_order_and_reuse_page_observations() {
    let worker = scan_test_worker();
    let tmp = tempfile::tempdir().unwrap();
    let mut config = fixture_config(
        tmp.path(),
        json!({
            "max_workers":4,
            "pdf_max_pages":2,
            "max_total_pdf_classification_pages":5,
            "max_pdf_text_extractions":1
        }),
        Some(&worker),
    );
    let scanner = Scanner::open(config.clone()).unwrap();
    let work = tmp.path().join("input");
    fs::write(work.join("01-blank.pdf"), pdf(&[None])).unwrap();
    fs::write(
        work.join("02-text.pdf"),
        pdf(&[None, Some("Amount 450 CNY")]),
    )
    .unwrap();
    fs::write(work.join("03-text.pdf"), pdf(&[Some("Amount 900 CNY")])).unwrap();
    let doctor = scanner.doctor().unwrap();
    assert_eq!(doctor.status, EngineStatus::Ok);
    let (cold, observed) = run_benchmark(&scanner);
    let cold_files = by_path(&cold);
    assert_eq!(cold_files[0].reason, Some("pdf_window_no_text"));
    let parsed = cold_files[1];
    assert!(parsed.excerpt.text.contains("450 CNY"));
    assert_eq!(parsed.parse_status, ParseStatus::Success);
    assert_eq!(parsed.worker_lane, WorkerLane::RustPdfProcessV3.as_str());
    assert_eq!(parsed.pdf_charged_pages, Some(2));
    assert_eq!(parsed.pdf_extraction_slot, Some(true));
    assert_eq!(parsed.pdf_error_code, None);
    let pages = parsed.pdf_pages().unwrap();
    assert_eq!(pages.checked_pages, [1, 2]);
    let observations = pages.observations.as_ref().unwrap();
    assert_eq!(
        observations
            .iter()
            .map(|page| (page.page, page.has_text))
            .collect::<Vec<_>>(),
        [(1, false), (2, true)]
    );
    assert_eq!(cold_files[2].parse_status, ParseStatus::NotParsed);
    assert!(cold_files[2].excerpt.text.is_empty());
    assert_eq!(
        cold_files[2].reason,
        Some("pdf_text_extraction_quota_exhausted")
    );
    assert_eq!(cold.stats.refill_rounds.len(), 1);
    assert!(cold.stats.classify_attempt_count > 0);
    let text_runtime = cold
        .files
        .iter()
        .zip(&observed)
        .find(|(file, _)| file.relative_path == "02-text.pdf")
        .unwrap()
        .1
        .pdf_runtime
        .as_ref()
        .unwrap();
    assert_eq!(text_runtime.status, ClassifyStatus::TextInParseWindow);
    assert_eq!(text_runtime.page_count, Some(2));
    assert_eq!(text_runtime.examined_pages, Some(2));
    assert!(text_runtime.native_page_reads >= 2);
    assert!(
        pdf_runtime(&observed).all(|audit| audit.requests == 1 && audit.native_document_opens == 1)
    );
    let (warm, warm_observed) = run_benchmark(&scanner);
    assert_same_admission(&cold, &warm);
    assert_eq!(warm.stats.parse_attempt_count, 0);
    assert_eq!(warm.stats.classify_attempt_count, 0);
    assert!(warm.stats.snapshot_hit);
    assert_eq!(warm.stats.refill_rounds, cold.stats.refill_rounds);
    assert_eq!(warm.peak_pdf_requests_in_flight, 0);
    assert_eq!(
        pdf_runtime(&warm_observed).count(),
        pdf_runtime(&observed).count()
    );
    assert!(pdf_runtime(&warm_observed).all(|audit| audit.requests == 0
        && audit.native_document_opens == 0
        && audit.native_page_reads == 0));

    fs::write(work.join("04-broken.pdf"), b"%PDF-1.7\ninvalid document\n").unwrap();
    config.scanner_settings.pdf_max_pages = Some(1);
    let narrower = Scanner::open(config).unwrap();
    let (cold, observed) = run_benchmark(&narrower);
    let cold_files = by_path(&cold);
    assert_eq!(cold_files[1].reason, Some("pdf_window_no_text"));
    assert!(cold_files[1].parse_truncated);
    assert!(cold_files[2].excerpt.text.contains("900 CNY"));
    assert_eq!(cold_files[3].reason, Some("pdf_damaged"));
    assert_eq!(cold.status, EngineStatus::Partial);
    assert!(cold
        .warnings
        .iter()
        .any(|warning| warning.error_code == ErrorCode::ParserFailed));
    assert!(
        pdf_runtime(&observed).all(|audit| audit.requests == 1 && audit.native_document_opens == 1)
    );
    let limits = cold_files[1].coverage_limits(&cold.source_profile);
    let audit = &limits["evidence_audit"];
    assert_eq!(
        audit["pdf_page_audit"],
        json!(cold_files[1].pdf_pages().unwrap())
    );
    assert_eq!(
        json!(cold_files[1].excerpt.omitted_ranges),
        json!([{"unit":"pdf_page", "start":2, "end":3, "label":"unread",
            "column_start":null, "column_end":null}])
    );
    assert_eq!(cold_files[3].parse_status, ParseStatus::Error);
    assert_eq!(cold_files[3].pdf_error_code, Some(ErrorCode::ParserFailed));
    let (warm, warm_observed) = run_benchmark(&narrower);
    assert_eq!(warm.status, EngineStatus::Partial);
    assert!(warm.stats.snapshot_hit);
    assert_eq!(
        pdf_runtime(&warm_observed).count(),
        pdf_runtime(&observed).count()
    );
    assert!(pdf_runtime(&warm_observed).all(|audit| audit.requests == 0));
}

#[test]
#[ignore = "requires a matching PDF worker with the pinned DLL and OCR model files"]
fn optional_ocr_keeps_native_priority_and_marks_qualified_image_evidence() {
    use daily_parsers::settings::{OCR_BACKEND, OCR_RANGE_LABEL};

    let worker = PathBuf::from(std::env::var_os("AI_DAILY_TEST_PDF_WORKER").expect("worker path"));
    let tmp = tempfile::tempdir().unwrap();
    let mut config = fixture_config(
        tmp.path(),
        json!({
            "max_workers": 1,
            "pdf_max_pages": 2,
            "pdf_image_ocr": {"enabled": true, "max_files": 2, "max_pages": 2},
        }),
        Some(&worker),
    );
    let scanner = Scanner::open(config.clone()).unwrap();
    if !daily_parsers::OCR_AVAILABLE {
        assert_eq!(
            scanner.doctor().unwrap_err().code,
            "SCANNER_OCR_UNAVAILABLE"
        );
        return;
    }
    let work = tmp.path().join("input");
    let images = include_bytes!("../../../pdf_worker/tests/fixtures/ocr-image-pages.pdf");
    fs::write(work.join("01-pictures.pdf"), images).unwrap();
    fs::write(work.join("02-pictures.pdf"), images).unwrap();
    fs::write(
        work.join("03-native.pdf"),
        pdf(&[Some("Native amount 450")]),
    )
    .unwrap();
    fs::write(work.join("04-blank.pdf"), pdf(&[None])).unwrap();
    assert_eq!(scanner.doctor().unwrap().status, EngineStatus::Ok);
    let (cold, observed) = run_benchmark(&scanner);
    let cold_files = by_path(&cold);
    let recognized = cold_files[0];
    assert_eq!(recognized.parser_backend, OCR_BACKEND);
    assert!(
        recognized.excerpt.text.contains("1936"),
        "{}",
        recognized.excerpt.text
    );
    let limits = recognized.coverage_limits(&cold.source_profile);
    let audit = &limits["evidence_audit"];
    assert_eq!(audit["text_unverified"], true);
    let ranges = recognized.excerpt.ranges.as_ref().unwrap();
    assert!(!ranges.is_empty());
    assert!(ranges
        .iter()
        .all(|range| range.label.as_deref() == Some(OCR_RANGE_LABEL)));
    assert_eq!(
        cold_files[1].reason,
        Some("pdf_image_ocr_page_quota_exhausted")
    );
    assert!(cold_files[2].excerpt.text.contains("Native amount 450"));
    assert_eq!(cold_files[3].reason, Some("pdf_window_no_text"));
    let runtime: Vec<_> = pdf_runtime(&observed).collect();
    assert_eq!(
        (runtime[0].requests, runtime[0].native_document_opens,),
        (2, 2)
    );
    assert!(runtime[1..].iter().all(|item| item.requests == 1));
    let (warm, warm_observed) = run_benchmark(&scanner);
    assert_same_admission(&cold, &warm);
    assert!(warm.stats.snapshot_hit);
    assert_eq!(pdf_runtime(&warm_observed).count(), runtime.len());
    assert!(pdf_runtime(&warm_observed).all(|item| item.requests == 0));

    config
        .scanner_settings
        .pdf_image_ocr
        .as_mut()
        .unwrap()
        .max_files = 1;
    let capped = run(&Scanner::open(config.clone()).unwrap());
    assert_eq!(
        by_path(&capped)[1].reason,
        Some("pdf_image_ocr_file_quota_exhausted")
    );
    config.scanner_settings.pdf_max_pages = Some(1);
    let (narrower, observed) = run_benchmark(&Scanner::open(config).unwrap());
    assert_eq!(by_path(&narrower)[0].reason, Some("pdf_window_no_text"));
    assert!(by_path(&narrower)[0].parse_truncated);
    assert_eq!(pdf_runtime(&observed).next().unwrap().requests, 1);

    let without_models = tmp.path().join("without-models");
    fs::create_dir(&without_models).unwrap();
    fs::copy(&worker, without_models.join("ai-daily-pdf-worker.exe")).unwrap();
    fs::copy(
        worker.with_file_name("pdfium.dll"),
        without_models.join("pdfium.dll"),
    )
    .unwrap();
    let bare = fixture(
        &without_models,
        json!({
            "pdf_max_pages": 2,
            "pdf_image_ocr": {"enabled": true, "max_files":1, "max_pages": 2},
        }),
        Some(&without_models.join("ai-daily-pdf-worker.exe")),
    );
    fs::write(without_models.join("input/images.pdf"), images).unwrap();
    let failed = run(&bare);
    let failed_file = &failed.files[0];
    assert_eq!(failed_file.reason, Some("pdf_image_ocr_failed"));
    assert_eq!(
        failed_file.ocr_tag.as_deref(),
        Some("PDF_OCR_MODEL_MISSING")
    );
}

fn pdf(pages: &[Option<&str>]) -> Vec<u8> {
    let children: String = (0..pages.len())
        .map(|i| format!("{} 0 R ", 4 + 2 * i))
        .collect();
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!(
            "<< /Type /Pages /Kids [{children}] /Count {} >>",
            pages.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    for (index, page) in pages.iter().enumerate() {
        let stream = page.map_or_else(String::new, |text| {
            format!("BT /F1 12 Tf 30 280 Td ({text}) Tj ET")
        });
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents {} 0 R /Resources << /Font << /F1 3 0 R >> >> >>",
            5 + 2 * index,
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{stream}\nendstream",
            stream.len()
        ));
    }
    let mut bytes = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::with_capacity(objects.len());
    for (index, object) in objects.iter().enumerate() {
        offsets.push(bytes.len());
        writeln!(&mut bytes, "{} 0 obj\n{object}\nendobj", index + 1).unwrap();
    }
    let xref = bytes.len();
    writeln!(
        &mut bytes,
        "xref\n0 {}\n0000000000 65535 f ",
        offsets.len() + 1
    )
    .unwrap();
    for offset in offsets {
        writeln!(&mut bytes, "{offset:010} 00000 n ").unwrap();
    }
    writeln!(
        &mut bytes,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF",
        objects.len() + 1
    )
    .unwrap();
    bytes
}
