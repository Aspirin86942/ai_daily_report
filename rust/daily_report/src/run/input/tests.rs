use super::*;

#[test]
fn scan_reasons_keep_their_coverage_codes_and_separate_omission_labels() {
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
    let mut scan = scanner
        .build_context(&ScanRequest {
            start_date: "1970-01-01".parse().unwrap(),
            end_date: "2099-12-31".parse().unwrap(),
            utc_window: None,
        })
        .unwrap();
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
