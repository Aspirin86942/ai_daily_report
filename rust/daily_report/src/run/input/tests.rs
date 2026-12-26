use super::*;

fn sample_scan() -> ScanResult {
    use crate::scan::{cache::CACHE_FILENAME, ScanRequest, Scanner, ScannerConfig};
    let root = tempfile::tempdir().unwrap();
    let work_dir = root.path().join("input");
    std::fs::create_dir(&work_dir).unwrap();
    std::fs::write(work_dir.join("note.txt"), "临时材料").unwrap();
    let scanner = Scanner::open(ScannerConfig {
        work_dir,
        scan_db_path: root.path().join("cache").join(CACHE_FILENAME),
        scanner_settings: Default::default(),
        pdf_worker_path: root.path().join("unused.exe"),
    })
    .unwrap();
    scanner
        .build_context(&ScanRequest {
            start_date: "1970-01-01".parse().unwrap(),
            end_date: "2099-12-31".parse().unwrap(),
            utc_window: None,
        })
        .unwrap()
}

fn warning_with_private_detail(error_code: ErrorCode) -> daily_parsers::settings::Diagnostic {
    daily_parsers::settings::Diagnostic {
        error_code,
        stage: daily_parsers::settings::DiagnosticStage::Parse,
        message: "private diagnostic".into(),
        file_path: Some("private-source.pdf".into()),
        backend: Some("private backend".into()),
        retryable: false,
    }
}

#[test]
fn scan_warnings_keep_wire_codes_and_hide_private_details() {
    let mut scan = sample_scan();
    scan.status = EngineStatus::Error;
    let mut expected = Vec::new();
    for &label in ErrorCode::WIRE_LABELS.iter().rev() {
        let code: ErrorCode = label.parse().unwrap();
        if code != ErrorCode::WorkerRssUnavailable {
            expected.push(label);
        }
        scan.warnings.extend([
            warning_with_private_detail(code),
            warning_with_private_detail(code),
        ]);
    }
    expected.push("SCAN_UNAVAILABLE");
    expected.sort_unstable();
    let mut gaps = Vec::new();
    scan_gaps(&scan, &mut gaps);
    sort_gaps(&mut gaps);
    assert_eq!(
        gaps.iter().map(|gap| gap.code.as_str()).collect::<Vec<_>>(),
        expected
    );
    for gap in &gaps {
        assert_eq!(gap.stage, "discovery");
        assert!(gap.source_id.is_none() && gap.relative_path.is_none());
        assert!(!gap.message.contains("private"));
    }
    assert_eq!(scan.warnings.len(), 2 * ErrorCode::WIRE_LABELS.len());
}

#[test]
fn partial_scan_adds_a_fallback_only_without_visible_gaps() {
    let mut scan = sample_scan();
    scan.status = EngineStatus::Partial;
    scan.warnings = vec![warning_with_private_detail(ErrorCode::WorkerRssUnavailable)];
    let mut gaps = Vec::new();
    scan_gaps(&scan, &mut gaps);
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].code, "SCAN_PARTIAL");
    scan_gaps(&scan, &mut gaps);
    assert_eq!(gaps.len(), 1);

    gaps.clear();
    scan.status = EngineStatus::Ok;
    scan_gaps(&scan, &mut gaps);
    assert!(gaps.is_empty());
    scan.status = EngineStatus::Partial;
    scan.warnings = vec![warning_with_private_detail(ErrorCode::ParserFailed); 1024];
    scan_gaps(&scan, &mut gaps);
    // 同一类告警必须在生成日报文字时就收口，不能等到与逐文件缺口合并后再去重。
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].code, "PARSER_FAILED");
}

#[test]
fn scan_reasons_keep_their_coverage_codes_and_separate_omission_labels() {
    let mut scan = sample_scan();
    let mut file = scan.files.pop().unwrap();
    for (status, primary) in [
        (ParseStatus::Success, "usable_excerpt"),
        (ParseStatus::NotParsed, "not_parsed"),
        (ParseStatus::Error, "parse_failed"),
        (ParseStatus::Timeout, "parse_failed"),
    ] {
        file.parse_status = status;
        assert_eq!(
            file.coverage_limits(&scan.source_profile)["evidence_audit"]["primary_status"],
            primary
        );
    }
    file.parse_status = ParseStatus::NotParsed;
    file.max_file_size_bytes = Some(3);
    file.excerpt = Default::default();
    // 只替换扫描结果中的公开标签，覆盖 OCR 分支不必启动 OCR 或外部模型。
    for (reason, code, omission, detail) in [
        (
            "semantic_file_quota_exhausted",
            "SCAN_FILE_BUDGET",
            "budget",
            "候选文件",
        ),
        (
            "pdf_classification_page_quota_exhausted",
            "PDF_CLASSIFICATION_BUDGET",
            "budget",
            "分类页数",
        ),
        (
            "pdf_text_extraction_quota_exhausted",
            "PDF_EXTRACTION_BUDGET",
            "budget",
            "正文提取",
        ),
        (
            "office_content_missing",
            "OFFICE_CONTENT_MISSING",
            "office_content_missing",
            "包元数据",
        ),
        (
            "file_size_policy",
            "FILE_SIZE_LIMIT",
            "file_size_policy",
            "上限 3 字节",
        ),
        (
            "pdf_image_ocr_file_quota_exhausted",
            "OCR_BUDGET",
            "ocr_budget",
            "文件额度",
        ),
        (
            "pdf_image_ocr_page_quota_exhausted",
            "OCR_BUDGET",
            "ocr_budget",
            "页数额度",
        ),
        (
            "pdf_image_ocr_timeout",
            "OCR_TIMEOUT",
            "read_failed",
            "到时限",
        ),
        (
            "pdf_image_ocr_failed",
            "OCR_UNAVAILABLE",
            "read_failed",
            "识字失败",
        ),
        (
            "legacy_issue",
            "SOURCE_UNAVAILABLE",
            "read_failed",
            "稳定版本",
        ),
    ] {
        file.reason = Some(reason);
        let mut gaps = Vec::new();
        let (tags, omitted) = file_gaps(&file, &mut gaps);
        assert_eq!(tags, BTreeSet::from([code]), "{reason}");
        assert_eq!(omitted.0, omission, "{reason}");
        assert_eq!(gaps.len(), 1, "{reason}");
        assert_eq!(gaps[0].stage, "parse");
        assert_eq!(gaps[0].code, code);
        assert!(gaps[0].message.contains(detail), "{reason}");
        assert_eq!(
            file.coverage_limits(&scan.source_profile)["evidence_audit"]["primary_reason"],
            reason
        );
    }
    file.parse_status = ParseStatus::Success;
    file.reason = Some("empty_document");
    assert_eq!(
        file.coverage_limits(&scan.source_profile)["evidence_audit"]["primary_status"],
        "empty_excerpt"
    );
    let mut gaps = Vec::new();
    let (tags, omitted) = file_gaps(&file, &mut gaps);
    assert_eq!(tags, BTreeSet::from(["EXCERPT_BOUNDED"]));
    assert_eq!(omitted.0, "no_usable_text");

    file.extension = ".pdf".into();
    file.reason = Some("pdf_protected");
    file.parse_status = ParseStatus::Error;
    file.pdf_error_code = Some(ErrorCode::PdfProtected);
    gaps.clear();
    let (tags, omitted) = file_gaps(&file, &mut gaps);
    assert_eq!(
        tags,
        BTreeSet::from(["SOURCE_UNAVAILABLE", "PDF_PROTECTED"])
    );
    assert_eq!(gaps.len(), 1);
    assert_eq!(omitted.0, "read_failed");
}

#[test]
fn notes_allow_a_bom_and_deduplication_at_the_unicode_limit() {
    let dir = tempfile::tempdir().unwrap();
    let date = NaiveDate::from_ymd_opt(2026, 11, 28).unwrap();
    let path = dir.path().join("2026-11-28.md");
    let notes = "🦀".repeat(2_000);
    let mut bytes = format!("\u{feff}{notes}").into_bytes();
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(personal_notes(dir.path(), date, &notes).unwrap(), notes);
    assert_eq!(
        personal_notes(dir.path(), date, "a").unwrap_err().code,
        "USER_INPUT_TOO_LARGE"
    );

    bytes.push(0xff);
    std::fs::write(path, bytes).unwrap();
    assert_eq!(
        personal_notes(dir.path(), date, "").unwrap_err().code,
        "USER_INPUT_TOO_LARGE"
    );
}
