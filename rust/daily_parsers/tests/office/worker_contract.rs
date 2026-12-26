use daily_parsers::contract::{ParseRequest, ParserBackend, WorkerLane};
use daily_parsers::office::{parse, MAX_XLSX_FILE_BYTES};
use daily_parsers::settings::{DiagnosticStage, ErrorCode, OfficeParseProfile, ParseStatus};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::time::UNIX_EPOCH;
use tempfile::tempdir;

// These methods are also part of the public const API.
const _: [&str; 5] = [
    ParserBackend::LightTextV2.as_str(),
    WorkerLane::RustCore.as_str(),
    ParseStatus::Success.as_str(),
    DiagnosticStage::Request.as_str(),
    ErrorCode::InvalidRequest.as_str(),
];

// Fixed variant/spelling pairs and their order come from the 99114f89 wire contract.
fn assert_wire_spellings<T>(cases: &[(T, &str)], as_str: fn(T) -> &'static str, labels: &[&str])
where
    T: Copy + std::fmt::Debug + PartialEq + serde::Serialize + serde::de::DeserializeOwned,
{
    assert!(labels.iter().copied().eq(cases.iter().map(|pair| pair.1)));
    for &(variant, spelling) in cases {
        assert_eq!(as_str(variant), spelling);
        assert_eq!(serde_json::to_value(variant).unwrap(), spelling);
        assert_eq!(
            serde_json::from_value::<T>(spelling.into()).unwrap(),
            variant
        );
    }

    let names = cases
        .iter()
        .map(|(_, spelling)| format!("`{spelling}`"))
        .collect::<Vec<_>>()
        .join(", ");
    let error = serde_json::from_value::<T>("unknown".into()).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("unknown variant `unknown`, expected one of {names}")
    );
}

#[test]
fn parser_backend_wire_contract() {
    use ParserBackend::*;
    let cases = [
        (LightTextV2, "light_text_v2"),
        (RustOfficeOxideV2, "rust_office_oxide_v2"),
        (RustXlsxBoundedV2, "rust_xlsx_bounded_v2"),
        (RustXlsCalamineV3, "rust_xls_calamine_v3"),
        (RustPdfiumV3, "rust_pdfium_v3"),
        (RustLegacyOfficeV3, "rust_legacy_office_v3"),
    ];
    assert_wire_spellings(&cases, ParserBackend::as_str, ParserBackend::WIRE_LABELS);
}

#[test]
fn worker_lane_wire_contract() {
    use WorkerLane::*;
    let cases = [
        (RustCore, "rust_core"),
        (RustOfficeProcessV3, "rust_office_process_v3"),
        (RustOfficeInProcess, "rust_office_in_process"),
        (RustPdfProcessV3, "rust_pdf_process_v3"),
    ];
    assert_wire_spellings(&cases, WorkerLane::as_str, WorkerLane::WIRE_LABELS);
}

#[test]
fn parse_status_wire_contract() {
    use ParseStatus::*;
    let cases = [
        (Success, "success"),
        (Error, "error"),
        (Timeout, "timeout"),
        (NotParsed, "not_parsed"),
    ];
    assert_wire_spellings(&cases, ParseStatus::as_str, ParseStatus::WIRE_LABELS);
}

#[test]
fn diagnostic_stage_wire_contract() {
    use DiagnosticStage::*;
    let cases = [
        (Request, "request"),
        (Discovery, "discovery"),
        (Cache, "cache"),
        (Parse, "parse"),
        (Context, "context"),
        (Process, "process"),
        (Doctor, "doctor"),
        (Internal, "internal"),
    ];
    assert_wire_spellings(
        &cases,
        DiagnosticStage::as_str,
        DiagnosticStage::WIRE_LABELS,
    );
}

#[test]
fn error_code_wire_contract() {
    use ErrorCode::*;
    let cases = [
        (InvalidRequest, "INVALID_REQUEST"),
        (ContractVersionMismatch, "CONTRACT_VERSION_MISMATCH"),
        (WorkDirNotFound, "WORK_DIR_NOT_FOUND"),
        (WorkDirNotDirectory, "WORK_DIR_NOT_DIRECTORY"),
        (DiscoveryEntryUnreadable, "DISCOVERY_ENTRY_UNREADABLE"),
        (FileTooLarge, "FILE_TOO_LARGE"),
        (ParserStartFailed, "PARSER_START_FAILED"),
        (ParserTimeout, "PARSER_TIMEOUT"),
        (ParserInvalidPayload, "PARSER_INVALID_PAYLOAD"),
        (ParserFailed, "PARSER_FAILED"),
        (PdfProtected, "PDF_PROTECTED"),
        (WorkerHandshakeFailed, "WORKER_HANDSHAKE_FAILED"),
        (WorkerVersionMismatch, "WORKER_VERSION_MISMATCH"),
        (WorkerBuildChanged, "WORKER_BUILD_CHANGED"),
        (SourceVersionChanged, "SOURCE_VERSION_CHANGED"),
        (CacheOpenFailed, "CACHE_OPEN_FAILED"),
        (CacheWriteFailed, "CACHE_WRITE_FAILED"),
        (ScanAlreadyRunning, "SCAN_ALREADY_RUNNING"),
        (RequestInProgress, "REQUEST_IN_PROGRESS"),
        (RequestIdConflict, "REQUEST_ID_CONFLICT"),
        (RunNotFound, "RUN_NOT_FOUND"),
        (RunCorrupt, "RUN_CORRUPT"),
        (ContextBudgetInvalid, "CONTEXT_BUDGET_INVALID"),
        (NotImplemented, "NOT_IMPLEMENTED"),
        (RustCoreCrashed, "RUST_CORE_CRASHED"),
        (StageDeadlineExhausted, "STAGE_DEADLINE_EXHAUSTED"),
        (BudgetModelMismatch, "BUDGET_MODEL_MISMATCH"),
        (
            ContextFixedSectionsOverBudget,
            "CONTEXT_FIXED_SECTIONS_OVER_BUDGET",
        ),
        (ProfileRouteInvariant, "PROFILE_ROUTE_INVARIANT"),
        (SourceFileLimitExceeded, "SOURCE_FILE_LIMIT_EXCEEDED"),
        (SourceGuardUnavailable, "SOURCE_GUARD_UNAVAILABLE"),
        (ScannerDbSchemaMismatch, "SCANNER_DB_SCHEMA_MISMATCH"),
        (DiagnosticsAggregated, "DIAGNOSTICS_AGGREGATED"),
        (
            SnapshotReuseProjectedAsFresh,
            "SNAPSHOT_REUSE_PROJECTED_AS_FRESH",
        ),
        (
            ParseCacheNotApplicableProjectedAsMiss,
            "PARSE_CACHE_NOT_APPLICABLE_PROJECTED_AS_MISS",
        ),
        (
            CacheMissReasonProjectedAsNewFile,
            "CACHE_MISS_REASON_PROJECTED_AS_NEW_FILE",
        ),
        (SourceGuardNotProjected, "SOURCE_GUARD_NOT_PROJECTED"),
        (WorkerRssUnavailable, "WORKER_RSS_UNAVAILABLE"),
        (InternalError, "INTERNAL_ERROR"),
    ];
    assert_wire_spellings(&cases, ErrorCode::as_str, ErrorCode::WIRE_LABELS);
    for (value, spelling) in cases {
        assert_eq!(spelling.parse::<ErrorCode>().unwrap(), value);
    }
    let unknown: serde::de::value::Error = "unknown".parse::<ErrorCode>().unwrap_err();
    let json_error = serde_json::from_value::<ErrorCode>("unknown".into()).unwrap_err();
    assert_eq!(unknown.to_string(), json_error.to_string());
}

#[test]
fn strict_worker_request_parses_bounded_xlsx() {
    let directory = tempdir().expect("temporary root should exist");
    let path = directory.path().join("工作 表.xlsx");
    write_minimal_xlsx(&path);
    let request = request_for(&path, source_version(&path), 1_000_000);

    let response = parse(&request).expect("xlsx should parse");

    assert_eq!(response.parser_backend, ParserBackend::RustXlsxBoundedV2);
    assert_eq!(response.worker_lane, WorkerLane::RustOfficeInProcess);
    assert!(response.content.contains("XLSX strict worker"));
    assert_eq!(response.observed_source_version, source_version(&path));
}

#[test]
fn strict_worker_request_parses_valid_docx_and_pptx() {
    for (file_name, extension, expected_text) in [
        ("modern_sample.docx", ".docx", "Rust DOCX worker content"),
        ("modern_sample.pptx", ".pptx", "Rust PPTX worker content"),
    ] {
        let path = fixture_path(file_name);
        let request = request_for_route(
            &path,
            extension,
            ParserBackend::RustOfficeOxideV2,
            source_version(&path),
            1_000_000,
        );

        let response = parse(&request).expect("office file should parse");

        assert_eq!(
            response.parser_backend,
            ParserBackend::RustOfficeOxideV2,
            "{extension}"
        );
        assert_eq!(
            response.worker_lane,
            WorkerLane::RustOfficeInProcess,
            "{extension}"
        );
        assert!(response.content.contains(expected_text), "{extension}");
        assert_eq!(response.observed_source_version, source_version(&path));
    }
}

#[test]
fn native_worker_reads_binary_legacy_office_with_audited_ranges() {
    for (name, extension, backend, expected) in [
        (
            "legacy_sample.doc",
            ".doc",
            ParserBackend::RustLegacyOfficeV3,
            "Legacy DOC worker content",
        ),
        (
            "legacy_sample.ppt",
            ".ppt",
            ParserBackend::RustLegacyOfficeV3,
            "Legacy PPT worker content",
        ),
        (
            "legacy_sample.xls",
            ".xls",
            ParserBackend::RustXlsCalamineV3,
            "Legacy XLS worker content",
        ),
    ] {
        let path = fixture_path(name);
        let original = fs::read(&path).unwrap();
        let mut request =
            request_for_route(&path, extension, backend, source_version(&path), 1_000_000);
        request.parser_limits.excel_max_rows = 1;
        request.parser_limits.excel_max_columns = 2;
        request.parser_limits.excel_max_sheets = 1;
        let result = parse(&request).unwrap();
        result.validate().unwrap();
        assert_eq!(result.parser_backend, backend);
        assert_eq!(result.worker_lane, WorkerLane::RustOfficeInProcess);
        assert!(
            result.content.contains(expected),
            "{name}: {}",
            result.content
        );
        assert!(!result.content.contains("Row beyond budget"));
        let audit = result.evidence_audit.unwrap();
        assert_eq!(
            audit.detected_format.as_deref(),
            Some(extension.trim_start_matches('.'))
        );
        assert!(!audit.read_ranges.unwrap().is_empty());
        assert!(audit
            .content_units
            .unwrap()
            .iter()
            .all(|unit| !unit.ranges.is_empty()
                || unit.kind == daily_parsers::contract::ContentUnitKind::Heading));
        assert_eq!(fs::read(path).unwrap(), original);
    }
}

#[test]
fn xls_utf16_formula_preserves_cached_text_and_audited_rows() {
    // Synthetic BIFF8 formula ="测试9号"; calamine 0.36.1 misread its UTF-16 bytes.
    let path = fixture_path("legacy_unicode_formula.xls");
    let original = fs::read(&path).unwrap();
    let request = request_for_route(
        &path,
        ".xls",
        ParserBackend::RustXlsCalamineV3,
        source_version(&path),
        1_000_000,
    );

    let result = parse(&request).unwrap();
    result.validate().unwrap();
    assert!(result.content.contains("测试9号"));
    assert!(result.content.contains("Legacy XLS worker content"));
    assert_eq!(result.parser_backend, ParserBackend::RustXlsCalamineV3);
    assert!(result
        .evidence_audit
        .unwrap()
        .read_ranges
        .unwrap()
        .iter()
        .any(|range| range.start == 4 && range.end == 5));
    assert_eq!(fs::read(path).unwrap(), original);
}

#[test]
fn format_detection_selects_one_native_parser_and_keeps_the_original_name() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("mislabeled.xls");
    write_minimal_xlsx(&path);
    let request = request_for_route(
        &path,
        ".xls",
        ParserBackend::RustXlsCalamineV3,
        source_version(&path),
        1_000_000,
    );
    let result = parse(&request).unwrap();
    result.validate().unwrap();
    assert_eq!(result.file_type, ".xls");
    assert_eq!(result.parser_backend, ParserBackend::RustXlsxBoundedV2);
    assert_eq!(
        result.evidence_audit.unwrap().detected_format.as_deref(),
        Some("xlsx")
    );
    assert!(result.content.contains("XLSX strict worker"));

    fs::copy(fixture_path("modern_sample.docx"), &path).unwrap();
    let request = request_for_route(
        &path,
        ".xls",
        ParserBackend::RustXlsCalamineV3,
        source_version(&path),
        1_000_000,
    );
    let result = parse(&request).unwrap();
    result.validate().unwrap();
    assert_eq!(result.parser_backend, ParserBackend::RustOfficeOxideV2);
    assert!(result.content.contains("Rust DOCX worker content"));
}

#[test]
fn office_admission_checks_the_main_part_type_without_requiring_a_manifest_for_minimal_xlsx() {
    let dir = tempdir().unwrap();
    let original = rich_fixture("settlement.xlsx");
    let path = dir.path().join("report.xls");
    let read = || {
        parse(&request_for_route(
            &path,
            ".xls",
            ParserBackend::RustXlsCalamineV3,
            source_version(&path),
            5_000_000,
        ))
    };
    write_minimal_xlsx(&path);
    assert_eq!(
        read().unwrap().parser_backend,
        ParserBackend::RustXlsxBoundedV2
    );
    let supported = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml";
    for kind in [
        "application/vnd.ms-excel.sheet.macroEnabled.main+xml",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.template.main+xml",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
    ] {
        edit_member(&original, &path, "[Content_Types].xml", |xml| {
            assert!(xml.contains(supported));
            xml.replace(supported, kind)
        });
        let error = read().unwrap_err();
        assert_eq!(error.error_code, ErrorCode::ParserFailed.as_str());
        assert_eq!(error.backend.as_deref(), Some("rust_xlsx_bounded_v2"));
    }
    for prefix in [
        r#"xmlns:alt="urn:example" alt:ContentType="application/xml""#,
        r#"ContentType="application/xml""#,
        r#"xmlns:alt="urn:example" alt:PartName="/other.xml""#,
        r#"PartName="/other.xml""#,
    ] {
        edit_member(&original, &path, "[Content_Types].xml", |xml| {
            let main = r#"PartName="/xl/workbook.xml""#;
            assert!(xml.contains(main));
            xml.replace(main, &format!("{prefix} {main}")).replace(
                supported,
                "application/vnd.ms-excel.sheet.macroEnabled.main+xml",
            )
        });
        assert_eq!(
            read().unwrap_err().error_code,
            ErrorCode::ParserFailed.as_str()
        );
    }
    edit_member(&original, &path, "[Content_Types].xml", |xml| {
        xml.replace("</Types>", r#"<Override PartName="/other.xml" ContentType="application/vnd.ms-excel.sheet.macroEnabled.main+xml"/></Types>"#)
    });
    assert_eq!(
        read().unwrap().parser_backend,
        ParserBackend::RustXlsxBoundedV2
    );
    edit_member(&original, &path, "[Content_Types].xml", |xml| {
        xml.replace(supported, "application/xml")
    });
    assert!(read().is_ok());
}

#[test]
fn office_admission_rejects_macro_word_and_presentation_content_even_with_root_relationships() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("slides.xls");
    for (name, supported, unsupported) in [
        (
            "modern_sample.docx",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
            "application/vnd.ms-word.document.macroEnabled.main+xml",
        ),
        (
            "modern_sample.pptx",
            "application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml",
            "application/vnd.ms-powerpoint.presentation.macroEnabled.main+xml",
        ),
    ] {
        edit_member(&fixture_path(name), &path, "[Content_Types].xml", |xml| {
            assert!(xml.contains(supported));
            xml.replace(supported, unsupported)
        });
        let request = request_for_route(
            &path,
            ".xls",
            ParserBackend::RustXlsCalamineV3,
            source_version(&path),
            1_000_000,
        );
        assert_eq!(parse(&request).unwrap_err().error_code, "PARSER_FAILED");
    }
}

#[test]
fn office_admission_enforces_the_detected_limits_before_reading_content() {
    use daily_parsers::office::{parse_with_routes, OfficeRoute};
    use std::time::{Duration, Instant};
    let dir = tempdir().unwrap();
    let path = dir.path().join("renamed.xls");
    write_minimal_xlsx(&path);
    let request = request_for_route(
        &path,
        ".xls",
        ParserBackend::RustXlsCalamineV3,
        source_version(&path),
        1_000_000,
    );
    let bytes = path.metadata().unwrap().len();
    let route = OfficeRoute {
        extension: ".xlsx".into(),
        backend: ParserBackend::RustXlsxBoundedV2,
        max_file_size_bytes: bytes,
        timeout_ms: 5_000,
    };
    let scan = |start, limit| parse_with_routes(&request, Some((start, &[limit])));
    let expired = Instant::now() - Duration::from_secs(6);
    let timed_out = scan(expired, route).unwrap_err();
    assert_eq!(timed_out.error_code, "PARSER_TIMEOUT");
    assert_eq!(timed_out.backend.as_deref(), Some("rust_xlsx_bounded_v2"));
    let smaller = OfficeRoute {
        extension: ".xlsx".into(),
        backend: ParserBackend::RustXlsxBoundedV2,
        max_file_size_bytes: bytes - 1,
        timeout_ms: 5_000,
    };
    assert_eq!(
        scan(Instant::now(), smaller).unwrap_err().error_code,
        "FILE_TOO_LARGE"
    );
}

#[test]
fn office_admission_reports_the_detected_backend_on_damaged_spreadsheet() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("source.xlsx");
    let file = dir.path().join("broken.xls");
    write_minimal_xlsx(&source);
    edit_member(&source, &file, "xl/workbook.xml", |_| "<workbook".into());
    let request = request_for_route(
        &file,
        ".xls",
        ParserBackend::RustXlsCalamineV3,
        source_version(&file),
        1_000_000,
    );
    let error = parse(&request).unwrap_err();
    assert_eq!(error.error_code, ErrorCode::ParserFailed.as_str());
    assert_eq!(error.backend.as_deref(), Some("rust_xlsx_bounded_v2"));
    assert_eq!(error.file_path.as_deref(), Some(request.file_path.as_str()));
}

#[test]
fn legacy_enablement_limits_and_corruption_are_enforced_by_the_worker() {
    let directory = tempdir().unwrap();
    for (name, extension) in [("legacy_sample.doc", ".doc"), ("legacy_sample.ppt", ".ppt")] {
        let path = fixture_path(name);
        let mut request = request_for_route(
            &path,
            extension,
            ParserBackend::RustLegacyOfficeV3,
            source_version(&path),
            1_000_000,
        );
        request.parser_limits.legacy_extensions_enabled = false;
        assert_eq!(
            parse(&request).unwrap_err().error_code,
            "UNSUPPORTED_EXTENSION"
        );
        request.parser_limits.legacy_extensions_enabled = true;
        request.parser_limits.document_excerpt_max_chars = 8;
        let result = parse(&request).unwrap();
        assert!(result.truncated);
        assert!(result.content.chars().count() <= 8);
        result.validate().unwrap();

        let corrupt = directory.path().join(name);
        fs::write(&corrupt, b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1private-123456").unwrap();
        let request = request_for_route(
            &corrupt,
            extension,
            ParserBackend::RustLegacyOfficeV3,
            source_version(&corrupt),
            1_000_000,
        );
        let error = parse(&request).unwrap_err();
        assert_eq!(error.error_code, "PARSER_FAILED");
        assert!(!error.retryable);
        assert!(!error.message.contains("123456"));
    }
}

#[test]
fn corrupt_xlsx_is_a_non_retryable_structured_failure() {
    let directory = tempdir().expect("temporary root should exist");
    let path = directory.path().join("corrupt.xlsx");
    fs::write(&path, b"not a zip").expect("corrupt fixture should be written");
    let request = request_for(&path, source_version(&path), 1_000_000);

    let error = parse(&request).expect_err("corrupt xlsx must fail");
    assert_eq!(error.error_code, "PARSER_FAILED");
    assert!(!error.retryable);
}

#[test]
fn corrupt_docx_and_pptx_are_non_retryable_structured_failures() {
    let directory = tempdir().expect("temporary root should exist");
    for (extension, backend) in [
        (".docx", ParserBackend::RustOfficeOxideV2),
        (".pptx", ParserBackend::RustOfficeOxideV2),
    ] {
        let path = directory.path().join(format!("corrupt{extension}"));
        fs::write(&path, b"not a zip").expect("corrupt fixture should be written");
        let request =
            request_for_route(&path, extension, backend, source_version(&path), 1_000_000);

        let error = parse(&request).expect_err("corrupt office must fail");
        assert_eq!(error.error_code, "PARSER_FAILED");
        assert!(!error.retryable, "{extension}");
    }
}

#[test]
fn worker_size_guard_runs_before_office_parser() {
    let directory = tempdir().expect("temporary root should exist");
    let path = directory.path().join("large.xlsx");
    fs::write(&path, b"not a zip").expect("fixture should be written");
    let request = request_for(&path, source_version(&path), 8);

    let error = parse(&request).expect_err("size guard must reject");
    assert_eq!(error.error_code, "FILE_TOO_LARGE");
}

#[test]
fn worker_rejects_a_stale_expected_source_version() {
    let directory = tempdir().expect("temporary root should exist");
    let path = directory.path().join("changed.xlsx");
    write_minimal_xlsx(&path);
    let request = request_for(&path, "mtime_ns=1:size=2".to_string(), 1_000_000);

    let error = parse(&request).expect_err("stale source must reject");
    assert_eq!(error.error_code, "SOURCE_VERSION_CHANGED");
    assert!(error.retryable);
}

#[test]
fn exact_xlsx_size_limit_is_inclusive_even_with_a_larger_request_budget() {
    fn append_padding(path: &std::path::Path, payload: u64) {
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        let mut zip = zip::ZipWriter::new_append(file).unwrap();
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("customXml/unused.xml", options).unwrap();
        if payload > 0 {
            zip.write_all(b"<padding/>").unwrap();
            std::io::copy(&mut std::io::repeat(b' ').take(payload - 10), &mut zip).unwrap();
        }
        zip.finish().unwrap();
    }

    let dir = tempdir().unwrap();
    let path = dir.path().join("limit.xlsx");
    write_minimal_xlsx(&path);
    append_padding(&path, 0);
    let overhead = fs::metadata(&path).unwrap().len();
    for size in [
        MAX_XLSX_FILE_BYTES - 1,
        MAX_XLSX_FILE_BYTES,
        MAX_XLSX_FILE_BYTES + 1,
    ] {
        write_minimal_xlsx(&path);
        append_padding(&path, size - overhead);
        assert_eq!(fs::metadata(&path).unwrap().len(), size);
        let request = request_for(&path, source_version(&path), MAX_XLSX_FILE_BYTES + 1);
        let result = parse(&request);
        if size <= MAX_XLSX_FILE_BYTES {
            let parsed = result.unwrap();
            assert!(parsed.content.contains("XLSX strict worker"));
            parsed.validate().unwrap();
        } else {
            assert_eq!(result.unwrap_err().error_code, "FILE_TOO_LARGE");
        }
    }
}

#[test]
fn oversized_xlsx_cell_keeps_only_complete_rows_and_later_files_parse() {
    let dir = tempdir().unwrap();
    let valid = dir.path().join("valid.xlsx");
    let oversized = dir.path().join("oversized.xlsx");
    write_minimal_xlsx(&valid);
    edit_member(&valid, &oversized, "xl/worksheets/sheet1.xml", |_| {
        format!(
        "<worksheet><sheetData><row r='1'><c><v>complete</v></c></row>+        <row r='2'><c><v>{}</v></c><c><v>incomplete row</v></c></row>+        </sheetData></worksheet>", "x".repeat(129 * 1024)
    )
    });
    let request = request_for(&oversized, source_version(&oversized), 5 * 1024 * 1024);
    let parsed = parse(&request).unwrap();
    assert!(parsed.truncated && parsed.content.contains("complete"));
    assert!(units(&parsed).all(|(_, ranges)| ranges.iter().all(|range| range.start != 2)));
    assert!(!parsed.content.contains("incomplete row"));
    let request = request_for(&valid, source_version(&valid), 1_000_000);
    assert!(parse(&request)
        .unwrap()
        .content
        .contains("XLSX strict worker"));
}

#[test]
fn deep_word_xml_and_excessive_zip_entries_fail_before_document_parsing() {
    let dir = tempdir().unwrap();
    let deep = dir.path().join("deep.docx");
    let original = fixture_path("modern_sample.docx");
    edit_member(&original, &deep, "word/document.xml", |_| {
        format!(
        "<w:document xmlns:w='http://schemas.openxmlformats.org/wordprocessingml/2006/main'><w:body>{}{}</w:body></w:document>",
        "<w:sdt>".repeat(110), "</w:sdt>".repeat(110)
    )
    });
    let request = request_for_route(
        &deep,
        ".docx",
        ParserBackend::RustOfficeOxideV2,
        source_version(&deep),
        1_000_000,
    );
    assert_eq!(parse(&request).unwrap_err().error_code, "PARSER_FAILED");

    let many = dir.path().join("many.xlsx");
    let mut zip = zip::ZipWriter::new(File::create(&many).unwrap());
    for i in 0..4097 {
        zip.start_file(
            format!("part{i}.xml"),
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    }
    zip.finish().unwrap();
    let request = request_for(&many, source_version(&many), 2_000_000);
    assert_eq!(parse(&request).unwrap_err().error_code, "PARSER_FAILED");
}

fn request_for(
    path: &std::path::Path,
    expected_source_version: String,
    max_file_size_bytes: u64,
) -> ParseRequest<OfficeParseProfile> {
    request_for_route(
        path,
        ".xlsx",
        ParserBackend::RustXlsxBoundedV2,
        expected_source_version,
        max_file_size_bytes,
    )
}

fn xlsx_contract_pair() -> (
    ParseRequest<OfficeParseProfile>,
    daily_parsers::contract::ParseResult,
) {
    let directory = tempdir().unwrap();
    let path = directory.path().join("sample.xlsx");
    write_minimal_xlsx(&path);
    let request = request_for(&path, source_version(&path), 1_000_000);
    let response = parse(&request).unwrap();
    (request, response)
}

#[test]
fn file_fields_apply_the_host_absolute_path_rule_in_both_directions() {
    let (mut request, mut response) = xlsx_contract_pair();
    request.file_path = "/tmp/a.xlsx".into();
    response.file_path.clone_from(&request.file_path);
    let expected = if cfg!(windows) {
        Err("file_path must be an absolute path".to_string())
    } else {
        Ok(())
    };
    assert_eq!(request.validate(), expected);
    assert_eq!(response.validate(), expected);
}

#[test]
fn request_and_result_share_file_field_grammar_before_version_and_route_checks() {
    let (mut request, mut response) = xlsx_contract_pair();
    // 路径预算按 UTF-8 字节计。这里只验证传输字段，无需在文件系统中创建超长文件名。
    let prefix = "C:\\文";
    let exact = format!(
        "{}{}.xlsx",
        prefix,
        "a".repeat(32_767 - prefix.len() - ".xlsx".len())
    );
    request.file_path.clone_from(&exact);
    response.file_path.clone_from(&exact);
    request.validate().unwrap();
    response.validate().unwrap();

    // 版本号刻意无效，这样即使后缀没有匹配的后端，也能单独观察前置语法检查。
    request.expected_source_version.clear();
    response.observed_source_version.clear();
    for suffix in [".1", ".ab09", &format!(".{}", "z".repeat(31))] {
        request.file_type = suffix.into();
        response.file_type = suffix.into();
        assert_eq!(
            request.validate().unwrap_err(),
            "invalid expected_source_version"
        );
        assert_eq!(
            response.validate().unwrap_err(),
            "invalid observed_source_version"
        );
    }
    for suffix in [
        "",
        ".",
        "xlsx",
        ".Xlsx",
        ".a-b",
        ".a_b",
        ".a.b",
        ".表",
        ".a\0",
        &format!(".{}", "z".repeat(32)),
    ] {
        request.file_type = suffix.into();
        response.file_type = suffix.into();
        let message = "file_type is not a normalized extension";
        assert_eq!(request.validate().unwrap_err(), message, "{suffix:?}");
        assert_eq!(response.validate().unwrap_err(), message, "{suffix:?}");
    }
    request.file_type = ".XLSX".into();
    response.file_type = ".XLSX".into();
    for invalid in [
        format!("{exact}x"),
        "C:relative.xlsx".into(),
        "C:\\test\0.xlsx".into(),
    ] {
        request.file_path.clone_from(&invalid);
        response.file_path = invalid;
        let message = "file_path must be an absolute path";
        assert_eq!(request.validate().unwrap_err(), message);
        assert_eq!(response.validate().unwrap_err(), message);
    }
}

#[test]
fn source_versions_keep_the_wire_grammar_for_both_request_and_result() {
    let (mut request, mut response) = xlsx_contract_pair();
    let wide = "9".repeat(80);
    for version in [
        "mtime_ns=0:size=00".to_owned(),
        format!("mtime_ns={wide}:size={wide}"),
    ] {
        request.expected_source_version = version.clone();
        response.observed_source_version = version;
        request.validate().unwrap();
        response.validate().unwrap();
    }
    for version in [
        "mtime_ns=:size=1",
        "mtime_ns=1:size=",
        "mtime_ns=-1:size=1",
        "mtime_ns=1:size=+1",
        "mtime_ns=１:size=2",
        "mtime_ns=1:size=2:extra=3",
        "mtime_ns=1:size=2 ",
        "mtime_ns=1:bytes=2",
        "mtime=1:size=2",
    ] {
        request.expected_source_version = version.to_owned();
        response.observed_source_version = version.to_owned();
        assert_eq!(
            request.validate().unwrap_err(),
            "invalid expected_source_version"
        );
        assert_eq!(
            response.validate().unwrap_err(),
            "invalid observed_source_version"
        );
    }
}

#[test]
fn in_process_request_rejects_drive_relative_or_nul_paths() {
    for path in [r"C:relative.xlsx", r"*:relative.xlsx", "C:\\test\0.xlsx"] {
        let request = request_for_route(
            std::path::Path::new(path),
            ".xlsx",
            ParserBackend::RustXlsxBoundedV2,
            "mtime_ns=1:size=1".into(),
            1024,
        );
        assert!(request.validate().is_err());
    }
}

pub(super) fn request_for_route(
    path: &std::path::Path,
    file_type: &str,
    backend: ParserBackend,
    expected_source_version: String,
    max_file_size_bytes: u64,
) -> ParseRequest<OfficeParseProfile> {
    ParseRequest {
        file_path: path.to_string_lossy().to_string(),
        file_type: file_type.to_string(),
        backend,
        remaining_timeout_ms: 30_000,
        max_file_size_bytes,
        parser_limits: OfficeParseProfile {
            primary_backend: ParserBackend::RustOfficeOxideV2.as_str().into(),
            legacy_extensions_enabled: true,
            excel_max_sheets: 2,
            excel_max_rows: 10,
            excel_max_columns: 12,
            docx_max_paragraphs: 80,
            docx_max_tables: 8,
            docx_table_max_rows: 20,
            docx_table_max_cols: 8,
            pptx_max_slides: 15,
            pptx_include_notes: true,
            document_excerpt_max_chars: 4000,
        },
        expected_source_version,
    }
}

pub(super) fn source_version(path: &std::path::Path) -> String {
    let metadata = fs::metadata(path).expect("fixture metadata should exist");
    let mtime_ns = metadata
        .modified()
        .expect("fixture mtime should exist")
        .duration_since(UNIX_EPOCH)
        .expect("fixture mtime should be after epoch")
        .as_nanos();
    format!("mtime_ns={mtime_ns}:size={}", metadata.len())
}

pub(super) fn fixture_path(file_name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join("fixtures")
        .join("worker_documents")
        .join(file_name)
        .canonicalize()
        .expect("committed Office fixture should exist")
}

pub(super) fn rich_fixture(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/office/fixtures")
        .join(name)
}

fn rich_request(
    path: &std::path::Path,
    backend: ParserBackend,
) -> ParseRequest<OfficeParseProfile> {
    let extension = format!(".{}", path.extension().unwrap().to_str().unwrap());
    request_for_route(path, &extension, backend, source_version(path), 1_000_000)
}

fn units(
    result: &daily_parsers::contract::ParseResult,
) -> impl Iterator<Item = (String, &[daily_parsers::contract::SourceRange])> {
    result
        .evidence_audit
        .as_ref()
        .unwrap()
        .content_units
        .as_ref()
        .unwrap()
        .iter()
        .map(|u| {
            (
                result
                    .content
                    .chars()
                    .skip(u.text_start as usize)
                    .take((u.text_end - u.text_start) as usize)
                    .collect(),
                u.ranges.as_slice(),
            )
        })
}

#[test]
fn daily_workbooks_keep_late_sheet_totals_and_right_column_provenance() {
    for (name, backend) in [
        ("settlement.xlsx", ParserBackend::RustXlsxBoundedV2),
        ("settlement.xls", ParserBackend::RustXlsCalamineV3),
    ] {
        let path = rich_fixture(name);
        for columns in [2, 12] {
            let mut request = rich_request(&path, backend);
            request.parser_limits.excel_max_rows = 6;
            request.parser_limits.excel_max_columns = columns;
            let parsed = parse(&request).unwrap();
            parsed.validate().unwrap();
            assert!(
                parsed.truncated && parsed.content.contains("[6] 结算汇总"),
                "{name}: {}",
                parsed.content
            );
            let (line, ranges) = units(&parsed)
                .find(|(t, _)| t.contains("W508") && t.contains("498765.43"))
                .unwrap();
            assert!(line.contains("实付额（元）") && line.contains("合计"));
            assert!(!line.contains("512345.67"));
            assert!(ranges.iter().any(|r| r.label.as_deref() == Some("结算汇总")
                && r.start == 508
                && r.end == 509
                && r.column_start == Some(23)
                && r.column_end == Some(24)));
            assert!(ranges.iter().all(|r| r.column_start != Some(22)));
            assert!(ranges
                .iter()
                .any(|r| r.start < 3 && r.column_start == Some(23)));
            if columns == 12 {
                assert!(units(&parsed).any(|(line, _)| line.contains("V508")
                    && line.contains("512345.67")
                    && !line.contains("498765.43")));
            }
            if name.ends_with(".xls") {
                assert!(parsed.content.contains("单位：元"));
                assert!(units(&parsed).any(|(line, _)| line.contains("W407")
                    && line.contains("932.75")
                    && line.contains("待核差异")));
            }
        }
    }
}

#[test]
fn daily_docx_keeps_identical_values_with_their_own_caption_and_units() {
    use daily_parsers::contract::SourceRangeUnit::*;
    let path = rich_fixture("scopes.docx");
    let parsed = parse(&rich_request(&path, ParserBackend::RustOfficeOxideV2)).unwrap();
    parsed.validate().unwrap();
    for (ordinal, title, other) in [
        (1, "表1 预算（万元）", "实付"),
        (2, "表2 实付（元）", "预算"),
    ] {
        let (text, ranges) = units(&parsed)
            .find(|(t, _)| t.contains(title) && t.contains("本期") && t.contains("12"))
            .unwrap();
        assert!(!text.contains(other));
        assert!(ranges
            .iter()
            .any(|r| r.unit == Paragraph && r.start == ordinal && r.end == ordinal + 1));
        assert!(ranges.iter().any(|r| r.unit == TableRow
            && r.start == 2
            && r.label == Some(format!("Table {ordinal}"))));
    }
}

#[test]
fn daily_pptx_keeps_group_notes_and_series_with_one_cached_point() {
    let path = rich_fixture("delivery.pptx");
    let mut request = rich_request(&path, ParserBackend::RustOfficeOxideV2);
    for notes in [true, false] {
        request.parser_limits.pptx_include_notes = notes;
        let parsed = parse(&request).unwrap();
        parsed.validate().unwrap();
        assert!(parsed.content.contains("交付台账"));
        assert_eq!(parsed.content.contains("批准前复核数量"), notes);
        let (line, ranges) = units(&parsed).find(|(t, _)| t.contains("7319")).unwrap();
        assert!(line.contains("barChart") && line.contains("实收") && line.contains("第三期"));
        assert_eq!(ranges.len(), 1);
        assert!(
            ranges[0].start == 1
                && ranges[0]
                    .label
                    .as_ref()
                    .unwrap()
                    .contains("/ppt/charts/chart1.xml")
        );
    }
}

// Rewrite only members of a temporary copy. The committed source documents remain immutable.
fn edit_member(
    source: &std::path::Path,
    dest: &std::path::Path,
    name: &str,
    edit: impl Fn(&str) -> String,
) {
    let mut input = zip::ZipArchive::new(File::open(source).unwrap()).unwrap();
    let mut output = zip::ZipWriter::new(File::create(dest).unwrap());
    for i in 0..input.len() {
        let mut member = input.by_index(i).unwrap();
        if member.name() != name {
            output.raw_copy_file(member).unwrap();
        } else {
            let mut xml = String::new();
            member.read_to_string(&mut xml).unwrap();
            output
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            output.write_all(edit(&xml).as_bytes()).unwrap();
        }
    }
    output.finish().unwrap();
}

#[test]
fn content_types_main_part_fallback_preserves_captions_and_chart_ranges() {
    let dir = tempdir().unwrap();
    for name in ["scopes.docx", "delivery.pptx"] {
        let original = rich_fixture(name);
        let copy = dir.path().join(name);
        edit_member(&original, &copy, "_rels/.rels", |xml| {
            let edited = xml.replace("relationships/officeDocument", "relationships/unused");
            assert_ne!(edited, xml);
            edited
        });
        let parse_file = |path: &std::path::Path| {
            parse(&rich_request(path, ParserBackend::RustOfficeOxideV2)).unwrap()
        };
        let expected = parse_file(&original);
        let actual = parse_file(&copy);
        assert_eq!(actual.content, expected.content);
        assert_eq!(actual.evidence_audit, expected.evidence_audit);
        assert_eq!(actual.truncated, expected.truncated);
    }
}

#[test]
fn cdata_keeps_chart_values_and_table_captions_attached_to_their_sources() {
    let dir = tempdir().unwrap();
    for (name, part, value, context) in [
        ("delivery.pptx", "ppt/charts/chart1.xml", "7319", "第三期"),
        ("scopes.docx", "word/document.xml", "表1 预算", "本期"),
    ] {
        let copy = dir.path().join(name);
        edit_member(&rich_fixture(name), &copy, part, |xml| {
            xml.replace(value, &format!("<![CDATA[{value}]]>"))
        });
        let parsed = parse(&rich_request(&copy, ParserBackend::RustOfficeOxideV2)).unwrap();
        parsed.validate().unwrap();
        assert!(
            units(&parsed).any(|(s, r)| s.contains(value) && s.contains(context) && !r.is_empty()),
            "{name}"
        );
    }
}

#[test]
fn pptx_uses_point_indices_and_only_the_slide_internal_chart_relationship() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("points.pptx");
    edit_member(
        &rich_fixture("delivery.pptx"),
        &file,
        "ppt/charts/chart1.xml",
        |xml| xml.replace("<c:pt idx=\"0\"><c:v>7319", "<c:pt idx=\"9\"><c:v>7319"),
    );
    let grouped = dir.path().join("grouped.pptx");
    edit_member(&file, &grouped, "ppt/slides/slide1.xml", |xml| {
        let start = xml.find("<p:graphicFrame>").unwrap();
        let end =
            start + xml[start..].find("</p:graphicFrame>").unwrap() + "</p:graphicFrame>".len();
        let mut updated = xml.to_owned();
        updated.replace_range(start..end, "");
        let group_end = updated.find("</p:grpSp>").unwrap();
        updated.insert_str(group_end, &xml[start..end]);
        updated
    });
    let parsed = parse(&rich_request(&grouped, ParserBackend::RustOfficeOxideV2)).unwrap();
    parsed.validate().unwrap();
    let (line, _) = units(&parsed).find(|(s, _)| s.contains("7319")).unwrap();
    assert!(line.contains("点 9") && !line.contains("第三期"));
    assert!(units(&parsed)
        .any(|(s, _)| s.contains("第三期") && s.contains("点 0") && !s.contains("7319")));
    let external = dir.path().join("external.pptx");
    edit_member(
        &grouped,
        &external,
        "ppt/slides/_rels/slide1.xml.rels",
        |xml| {
            xml.replace(
                "Target=\"../charts/chart1.xml\"",
                "TargetMode=\"External\" Target=\"../charts/chart1.xml\"",
            )
        },
    );
    let parsed = parse(&rich_request(&external, ParserBackend::RustOfficeOxideV2)).unwrap();
    assert!(parsed.truncated && parsed.content.contains("交付台账"));
    assert!(!parsed.content.contains("7319"));
}

#[test]
fn docx_caption_fields_stay_with_their_paragraph_and_preserve_source_ranges() {
    use daily_parsers::contract::SourceRangeUnit::{Paragraph, TableRow};
    let dir = tempdir().unwrap();
    for (name, field, expected) in [
        ("simple", r#"<w:fldSimple w:instr="SEQ Table"/>"#, true),
        (
            "split",
            "<w:r><w:instrText>SEQ </w:instrText></w:r><w:r><w:instrText>表格</w:instrText></w:r>",
            true,
        ),
        (
            "deleted",
            "<w:del><w:r><w:instrText>SEQ Table</w:instrText></w:r></w:del>",
            false,
        ),
        ("figure", r#"<w:fldSimple w:instr="SEQ Figure"/>"#, false),
        // 旧版只对文字和 instrText 应用删除标记过滤。改变简单域的历史行为需单独确认。
        (
            "deleted_simple",
            r#"<w:del><w:fldSimple w:instr="SEQ Table"/></w:del>"#,
            true,
        ),
    ] {
        let file = dir.path().join(format!("{name}.docx"));
        edit_member(
            &rich_fixture("scopes.docx"),
            &file,
            "word/document.xml",
            |xml| {
                xml.replace(r#"<w:pPr><w:pStyle w:val="Caption"/></w:pPr>"#, "")
                    .replacen("<w:body><w:p>", &format!("<w:body><w:p>{field}"), 1)
            },
        );
        let parsed = parse(&rich_request(&file, ParserBackend::RustOfficeOxideV2)).unwrap();
        parsed.validate().unwrap();
        for (label, attached) in [("Table 1", expected), ("Table 2", false)] {
            let (text, ranges) = units(&parsed)
                .find(|(text, ranges)| {
                    text.contains("本期")
                        && ranges
                            .iter()
                            .any(|r| r.unit == TableRow && r.label.as_deref() == Some(label))
                })
                .unwrap_or_else(|| panic!("{name}: missing {label}"));
            assert_eq!(
                text.contains("表1 预算（万元）"),
                attached,
                "{name} {label}"
            );
            assert!(!text.contains("表2 实付（元）"), "{name} {label}");
            let paragraphs: Vec<_> = ranges
                .iter()
                .filter(|r| r.unit == Paragraph)
                .map(|r| (r.start, r.end))
                .collect();
            assert_eq!(
                paragraphs,
                if attached { vec![(1, 2)] } else { vec![] },
                "{name} {label}"
            );
        }
    }
}

#[test]
fn intrinsically_captioned_docx_rows_do_not_inherit_a_nearby_paragraph() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("native.docx");
    edit_member(
        &rich_fixture("scopes.docx"),
        &file,
        "word/document.xml",
        |xml| {
            xml.replacen(
                "<w:tblPr>",
                "<w:tblPr><w:tblCaption w:val=\"期末库存（件）\"/>",
                1,
            )
        },
    );
    let parsed = parse(&rich_request(&file, ParserBackend::RustOfficeOxideV2)).unwrap();
    parsed.validate().unwrap();
    let (text, ranges) = units(&parsed)
        .find(|(s, _)| s.contains("本期") && s.contains("期末库存（件）"))
        .unwrap();
    assert!(!text.contains("预算") && ranges.len() == 1);
    assert!(ranges[0].label.as_deref() == Some("Table 1"));
}

#[test]
fn repeated_shared_values_charge_each_reference_and_skipped_items_keep_their_ids() {
    let dir = tempdir().unwrap();
    let original = dir.path().join("original.xlsx");
    let file = dir.path().join("shared.xlsx");
    write_minimal_xlsx(&original);
    edit_member(&original, &file, "xl/worksheets/sheet1.xml", |_| {
        let repeated = "<c t='s'><v>0</v></c>".repeat(32);
        format!(
            "<worksheet><sheetData>
            <row r='1'><c><v>项目</v></c></row>
            <row r='2'><c><v>over-budget</v></c>{repeated}</row>
            <row r='3'><c><v>missing-label</v></c><c t='s'><v>1</v></c></row>
            <row r='4'><c t='s'><v><![CDATA[2]]></v></c></row>
        </sheetData></worksheet>"
        )
    });
    let handle = File::options().read(true).write(true).open(&file).unwrap();
    let mut zip = zip::ZipWriter::new_append(handle).unwrap();
    zip.start_file(
        "xl/sharedStrings.xml",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    write!(
        zip,
        "<sst><si><t>{}</t></si><si><t>{}</t></si><si><t>尾部<![CDATA[证据]]></t></si></sst>",
        "x".repeat(64 * 1024),
        "y".repeat(129 * 1024)
    )
    .unwrap();
    drop(zip.finish().unwrap());
    let parsed = parse(&rich_request(&file, ParserBackend::RustXlsxBoundedV2)).unwrap();
    parsed.validate().unwrap();
    assert!(parsed.truncated);
    assert!(!parsed.content.contains("over-budget") && !parsed.content.contains("missing-label"));
    assert!(units(&parsed).any(|(text, ranges)| text.contains("尾部证据") && ranges[0].start == 4));
    let read = parsed.evidence_audit.unwrap().read_ranges.unwrap();
    assert_eq!(read.iter().map(|r| r.start).collect::<Vec<_>>(), [1, 4]);
}

#[test]
fn mixed_shared_indices_skip_only_invalid_rows_and_preserve_positions() {
    let dir = tempdir().unwrap();
    let original = dir.path().join("original.xlsx");
    let file = dir.path().join("mixed.xlsx");
    write_minimal_xlsx(&original);
    edit_member(&original, &file, "xl/worksheets/sheet1.xml", |_| {
        "<worksheet><sheetData>
        <row><c><v>项目</v></c><c><v>金额</v></c></row>
        <row><c><v>甲</v></c><c><v>12</v></c></row>
        <row><c><v>999</v></c><c t='s'><v>bad-id</v></c></row>
        <row><c t='s'><v>18446744073709551616</v></c><c><v>999</v></c></row>
        <row><c t='s'><v>7</v></c><c><v>999</v></c></row>
        <row><c><v>乙</v></c><c><v>34</v></c></row>
        </sheetData></worksheet>"
            .into()
    });
    let mut req = rich_request(&file, ParserBackend::RustXlsxBoundedV2);
    let parsed = parse(&req).unwrap();
    parsed.validate().unwrap();
    assert!(parsed.truncated && !parsed.content.contains("999"));
    assert!(parsed.content.contains("甲 | 12") && parsed.content.contains("乙 | 34"));
    let read = parsed.evidence_audit.unwrap().read_ranges.unwrap();
    assert_eq!(read.iter().map(|r| r.start).collect::<Vec<_>>(), [1, 2, 6]);
    req.parser_limits.document_excerpt_max_chars = 1;
    let limited = parse(&req).unwrap();
    assert!(limited.truncated && limited.content.is_empty());
    assert_eq!(limited.evidence_audit.unwrap().read_ranges.unwrap(), read);
}

fn preview_rows(rows: &str, cap: u64, max_rows: u64) -> daily_parsers::contract::ParseResult {
    let dir = tempdir().unwrap();
    let original = dir.path().join("base.xlsx");
    let path = dir.path().join("sample.xlsx");
    write_minimal_xlsx(&original);
    edit_member(&original, &path, "xl/worksheets/sheet1.xml", |_| {
        format!("<worksheet><sheetData>{rows}</sheetData></worksheet>")
    });
    let mut req = rich_request(&path, ParserBackend::RustXlsxBoundedV2);
    req.parser_limits.excel_max_rows = max_rows;
    req.parser_limits.document_excerpt_max_chars = cap;
    let result = parse(&req).unwrap();
    result.validate().unwrap();
    result
}

fn write_two_sheets(file: &std::path::Path, sheets: [(&str, &str); 2]) {
    let mut archive = zip::ZipWriter::new(File::create(file).unwrap());
    let mut part = |path: &str, xml: String| {
        archive
            .start_file(path, zip::write::SimpleFileOptions::default())
            .unwrap();
        archive.write_all(xml.as_bytes()).unwrap();
    };
    part(
        "xl/workbook.xml",
        format!(
            "<workbook xmlns:r='http://schemas.openxmlformats.org/officeDocument/2006/relationships'><sheets>
             <sheet name='{}' sheetId='1' r:id='s1'/><sheet name='{}' sheetId='2' r:id='s2'/>
             </sheets></workbook>", sheets[0].0, sheets[1].0
        ),
    );
    part(
        "xl/_rels/workbook.xml.rels",
        "<Relationships>
         <Relationship Id='s1' Type='worksheet' Target='worksheets/sheet1.xml'/>
         <Relationship Id='s2' Type='worksheet' Target='worksheets/sheet2.xml'/>
         </Relationships>"
            .into(),
    );
    for (i, (_, rows)) in sheets.iter().enumerate() {
        part(
            &format!("xl/worksheets/sheet{}.xml", i + 1),
            format!("<worksheet><sheetData>{rows}</sheetData></worksheet>"),
        );
    }
    archive.finish().unwrap();
}

#[test]
fn sheet_omission_marks_the_result_even_when_every_rendered_row_fits() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("small.xlsx");
    let a = "<row><c><v>首表原文</v></c><c><v>1</v></c></row>";
    let b = "<row><c><v>次表原文</v></c><c><v>2</v></c></row>";
    write_two_sheets(&path, [("A", a), ("B", b)]);
    let mut request = request_for(&path, source_version(&path), 1_000_000);
    let all = parse(&request).unwrap();
    all.validate().unwrap();
    assert!(!all.truncated);
    assert!(all.content.contains("首表原文") && all.content.contains("次表原文"));
    request.parser_limits.excel_max_sheets = 1;
    let first = parse(&request).unwrap();
    first.validate().unwrap();
    assert!(first.truncated);
    assert!(first.content.contains("首表原文") && !first.content.contains("次表原文"));
}

#[test]
fn workbook_signal_beats_ordinary_rows_in_either_sheet_order() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("signals.xlsx");
    let ordinary = "<row><c><v>项目</v></c><c><v>数量</v></c></row>
        <row><c><v>行政耗材</v></c><c><v>3</v></c></row>";
    for (label, amount) in [
        ("异常：退款金额超过审批单金额", "3580.75"),
        ("合计：本月已登记到账的验收款", "12580.75"),
    ] {
        let cash = format!(
            "<row><c><v>项目</v></c><c><v>金额</v></c></row>
             <row><c><v>日常收款：华东项目第三期进度款</v></c><c><v>128.5</v></c></row>
             <row><c><v>{label}</v></c><c><v>{amount}</v></c></row>"
        );
        let mut sheets = [("收款", cash.as_str()), ("用量", ordinary)];
        for _ in 0..2 {
            write_two_sheets(&file, sheets);
            let mut req = rich_request(&file, ParserBackend::RustXlsxBoundedV2);
            for cap in [100, 250] {
                req.parser_limits.document_excerpt_max_chars = cap;
                let parsed = parse(&req).unwrap();
                parsed.validate().unwrap();
                assert!(parsed.content.chars().count() <= cap as usize);
                assert_eq!(parsed.content.contains("行政耗材"), cap == 250);
                assert_eq!(parsed.content.contains("128.5"), cap == 250);
                assert!(parsed.content.contains("项目 | 金额"));
                let (line, refs) = units(&parsed)
                    .find(|(line, _)| line.contains(label))
                    .unwrap();
                assert!(line.contains(amount));
                assert_eq!(refs[0].label.as_deref(), Some("收款"));
                assert_eq!(
                    (refs[0].start, refs[0].column_start, refs[0].column_end),
                    (3, Some(1), Some(3))
                );
            }
            sheets.reverse();
        }
    }
}

fn assert_sheet_unit(
    result: &daily_parsers::contract::ParseResult,
    sheet: &str,
    expected: &str,
    kind: daily_parsers::contract::ContentUnitKind,
    cells: &[(u64, u64, u64)],
) {
    let (index, (_, ranges)) = units(result)
        .enumerate()
        .find(|(_, (text, _))| text == expected)
        .unwrap_or_else(|| panic!("missing {expected:?} in {:?}", result.content));
    let audit = result.evidence_audit.as_ref().unwrap();
    assert_eq!(audit.content_units.as_ref().unwrap()[index].kind, kind);
    assert_eq!(ranges.len(), cells.len());
    for (r, &(row, start, end)) in ranges.iter().zip(cells) {
        assert_eq!(r.label.as_deref(), Some(sheet));
        assert_eq!(r.unit, daily_parsers::contract::SourceRangeUnit::SheetRow);
        assert_eq!((r.start, r.end), (row, row + 1));
        assert_eq!((r.column_start, r.column_end), (Some(start), Some(end)));
    }
}

#[test]
fn sheet_scope_settlement_retains_the_table_and_exact_summary_window() {
    use daily_parsers::contract::ContentUnitKind::{TableHeader, Total};
    use std::fmt::Write;

    let mut rows = "<row><c><v>项目</v></c><c><v>实付（元）</v></c></row>".to_owned();
    let mut expected =
        "# XLSX preview\n## Sheet: Data\n| 项目 | 实付（元） |\n| --- | --- |".to_owned();
    for n in 1..=30 {
        let amount = (n + 1) * 100;
        write!(
            rows,
            "<row><c><v>项目{n:02}</v></c><c><v>{amount}.25</v></c></row>"
        )
        .unwrap();
        write!(expected, "\n| 项目{n:02} | {amount}.25 |").unwrap();
    }
    rows.push_str("<row><c><v>合计</v></c><c><v>498765.43</v></c></row>");
    let summary = "读取窗口统计：本表头对应的已读数据行 30 条。统计仅指本次读取范围。";
    write!(expected, "\n| 合计 | 498765.43 |\n{summary}").unwrap();
    let parsed = preview_rows(&rows, expected.chars().count() as u64, 50);
    assert_eq!(parsed.content, expected);
    assert!(!parsed.truncated);
    assert_sheet_unit(
        &parsed,
        "Data",
        "| 项目 | 实付（元） |",
        TableHeader,
        &[(1, 1, 3)],
    );
    assert_sheet_unit(&parsed, "Data", "| --- | --- |", TableHeader, &[(1, 1, 3)]);
    assert_sheet_unit(
        &parsed,
        "Data",
        "| 合计 | 498765.43 |",
        Total,
        &[(32, 1, 3)],
    );
    let (text, ranges) = units(&parsed).last().unwrap();
    assert_eq!(text, summary);
    let [range] = ranges else {
        panic!("unexpected summary ranges {ranges:?}")
    };
    assert_eq!(range.label.as_deref(), Some("Data"));
    assert_eq!(
        (range.start, range.end, range.column_start, range.column_end),
        (2, 32, Some(1), Some(3))
    );
}

#[test]
fn sheet_scope_unconfirmed_first_row_is_not_a_header() {
    for (key, title, next) in [
        ("项目", "实付（元）", "未确认"),
        ("项目", "实付（元）", "2026年第3期"),
        ("项目", "实付（元）", "-3,58.00"),
        ("甲公司", "未确认", "20"),
    ] {
        let rows = format!(
            "<row><c><v>{key}</v></c><c><v>{title}</v></c></row>
             <row><c><v>乙公司</v></c><c><v>{next}</v></c></row>"
        );
        let parsed = preview_rows(&rows, 6000, 50);
        assert_sheet_unit(
            &parsed,
            "Data",
            &format!("| {key} | {title} |"),
            daily_parsers::contract::ContentUnitKind::TableRow,
            &[(1, 1, 3)],
        );
        assert!(!parsed.content.contains("---"));
    }
}

#[test]
fn sheet_scope_confirmed_payment_uses_only_the_applicable_unit() {
    for (title, note) in [("实付", "（金额单位：万元）"), ("实付（元）", "")] {
        let rows = format!(
            "<row><c><v>金额单位：万元</v></c></row>
             <row><c><v>项目</v></c><c r='V2'><v>{title}</v></c></row>
             <row><c><v>合计</v></c><c r='V3'><v>-3,580.00</v></c></row>"
        );
        let parsed = preview_rows(&rows, 100, 3);
        let mut refs = vec![(3, 22, 23), (2, 22, 23), (3, 1, 2)];
        if !note.is_empty() {
            refs.push((1, 1, 2));
        }
        assert_sheet_unit(
            &parsed,
            "Data",
            &format!("V3 {title} = -3,580.00（A3 合计）{note}"),
            daily_parsers::contract::ContentUnitKind::Total,
            &refs,
        );
    }
}

#[test]
fn sheet_scope_sparse_quantity_breaks_the_previous_amount_unit() {
    for key in ["", "<c><v>商品</v></c>", "<c><v>产品</v></c>"] {
        let rows = format!(
            "<row><c><v>清单</v></c></row>
             <row><c><v>摘要</v></c><c r='V2'><v>收款金额（万元）</v></c></row>
             <row><c><v>甲</v></c><c r='V3'><v>2</v></c></row>
             <row>{key}<c r='V4'><v>数量</v></c></row>
             <row><c><v>乙</v></c><c r='V5'><v>46</v></c></row>
             <row><c><v>合计</v></c><c r='V6'><v>46</v></c></row>"
        );
        for (cap, limit) in [(100, 2), (6000, 50)] {
            let parsed = preview_rows(&rows, cap, limit);
            assert_sheet_unit(
                &parsed,
                "Data",
                "V6 数量 = 46（A6 合计）",
                daily_parsers::contract::ContentUnitKind::Total,
                &[(6, 22, 23), (4, 22, 23), (6, 1, 2)],
            );
            assert_eq!(parsed.truncated, limit == 2);
        }
    }
}

#[test]
fn sheet_scope_digits_in_titles_and_single_name_records_stay_distinct() {
    use daily_parsers::contract::ContentUnitKind::{TableRow, Total};
    let rows = "<row><c><v>项目</v></c><c r='V1'><v>2026年收款金额（元）</v></c></row>
        <row><c><v>甲</v></c><c r='V2'><v>10</v></c></row>
        <row><c><v>名称</v></c></row>
        <row><c r='V4'><v>姓名</v></c></row>
        <row><c><v>合计</v></c><c r='V5'><v>10</v></c></row>";
    let parsed = preview_rows(rows, 6000, 50);
    assert_sheet_unit(&parsed, "Data", "A3=名称", TableRow, &[(3, 1, 2)]);
    assert_sheet_unit(&parsed, "Data", "V4=姓名", TableRow, &[(4, 22, 23)]);
    assert_sheet_unit(
        &parsed,
        "Data",
        "V5 2026年收款金额（元） = 10（A5 合计）",
        Total,
        &[(5, 22, 23), (1, 22, 23), (5, 1, 2)],
    );
}

#[test]
fn sheet_scope_zero_sum_survives_without_accepting_formula_padding() {
    let rows = "<row><c><v>业绩表</v></c></row>
        <row><c><v>姓名</v></c><c r='V2'><v>收款金额</v></c></row>
        <row><c><v>甲</v></c><c r='V3'><v>150</v></c></row>
        <row><c><v>乙</v></c><c r='V4'><v>-150</v></c></row>
        <row><c r='V5'><f>SUM(V3:V4)</f><v>0</v></c></row>
        <row><c r='V6'><f>IF(A6=0,0,1)</f><v>0</v></c></row>";
    for limit in [2, 50] {
        let parsed = preview_rows(rows, 6000, limit);
        assert_sheet_unit(
            &parsed,
            "Data",
            "V5 收款金额 = 0",
            daily_parsers::contract::ContentUnitKind::Total,
            &[(5, 22, 23), (2, 22, 23)],
        );
        assert!(!parsed.content.contains("V6"));
    }
}

#[test]
fn sheet_scope_text_amounts_remain_verbatim_totals_at_the_exact_budget() {
    for value in ["3,580.00", "-3,580.00", "3580元", "-3,580.00万元"] {
        let rows = format!(
            "<row><c><v>项目</v></c><c><v>摘要</v></c><c><v>金额</v></c></row>
             <row><c><v>甲</v></c><c><v>货款</v></c><c><v>1123</v></c></row>
             <row><c><v>乙</v></c><c><v>货款</v></c><c><v>2457</v></c></row>
             <row><c><v>总计</v></c><c><v>收款金额</v></c><c t='inlineStr'><is><t>{value}</t></is></c></row>"
        );
        let line = format!("| 总计 | 收款金额 | {value} |");
        let expected = format!(
            "# XLSX preview\n## Sheet: Data\n| 项目 | 摘要 | 金额 |\n| --- | --- | --- |\n{line}"
        );
        let cap = expected.chars().count() as u64;
        for (chars, limit) in [(cap, 2), (6000, 50)] {
            let parsed = preview_rows(&rows, chars, limit);
            assert_sheet_unit(
                &parsed,
                "Data",
                &line,
                daily_parsers::contract::ContentUnitKind::Total,
                &[(4, 1, 4)],
            );
            if limit == 2 {
                assert_eq!(parsed.content, expected);
            }
        }
        let short = preview_rows(&rows, cap - 1, 2);
        assert!(short.truncated && !short.content.contains(value));
    }
}

#[test]
fn sheet_scope_split_alert_amount_precedes_other_sheets_ordinary_rows() {
    use daily_parsers::contract::ContentUnitKind::TableRow;
    let dir = tempdir().unwrap();
    let file = dir.path().join("split.xlsx");
    let stock = "<row><c><v>项目</v></c><c><v>数量</v></c></row>
        <row><c><v>库存</v></c><c><v>63215</v></c></row>";
    for (title, value, full) in [("金额", "98765", 158), ("实付（元）", "-3,580.00", 168)] {
        let cash = format!(
            "<row><c><v>项目</v></c><c r='V1'><v>{title}</v></c><c><v>状态</v></c></row>
        <row><c><v>甲</v></c><c r='V2'><v>{value}</v></c><c><v>异常</v></c></row>"
        );
        let mut sheets = [("B", stock), ("A", cash.as_str())];
        for _ in 0..2 {
            write_two_sheets(&file, sheets);
            let mut req = rich_request(&file, ParserBackend::RustXlsxBoundedV2);
            for cap in [132, 140, full - 1, full] {
                req.parser_limits.document_excerpt_max_chars = cap;
                let parsed = parse(&req).unwrap();
                parsed.validate().unwrap();
                assert_sheet_unit(
                    &parsed,
                    "A",
                    &format!("V2 {title} = {value}（A2 甲）"),
                    TableRow,
                    &[(2, 22, 23), (1, 22, 23), (2, 1, 2)],
                );
                assert_sheet_unit(
                    &parsed,
                    "A",
                    "W2 状态 = 异常（A2 甲）",
                    TableRow,
                    &[(2, 23, 24), (1, 23, 24), (2, 1, 2)],
                );
                assert!(parsed.content.chars().count() <= cap as usize);
                assert_eq!(parsed.content.contains("63215"), cap == full);
                assert_eq!(parsed.truncated, cap < full);
            }
            sheets.reverse();
        }
    }
}

#[test]
fn sampled_late_header_qualifies_its_total_without_the_previous_unit() {
    let mut rows = "<row><c><v>项目</v></c><c r='V1'><v>金额</v></c></row>
        <row><c><v>金额单位：万元</v></c></row>"
        .to_owned();
    for n in 3..53 {
        rows.push_str(&format!(
            "<row><c><v>合同{n}</v></c><c r='V{n}'><v>{n}</v></c></row>"
        ));
    }
    rows.push_str(
        "<row><c><v>项目</v></c><c r='V53'><v>数量</v></c></row>
        <row><c><v>合计</v></c><c r='V54'><v>350</v></c></row>",
    );
    for limit in [1, 2, 3, 50, 100] {
        for cap in [100, 6000] {
            let parsed = preview_rows(&rows, cap, limit);
            let (line, refs) = units(&parsed)
                .find(|(line, _)| line.starts_with("V54 "))
                .unwrap();
            assert!(!line.contains("金额") && !line.contains("万元"), "{line}");
            assert_eq!(line.contains("数量"), limit >= 2);
            assert!(line.contains("= 350"));
            assert_eq!((refs[0].start, refs[0].column_start), (54, Some(22)));
            assert!(refs.iter().all(|r| matches!(r.start, 53 | 54)));
            assert_eq!(
                refs.iter()
                    .any(|r| r.start == 53 && r.column_start == Some(22)),
                limit >= 2
            );
            let read = parsed
                .evidence_audit
                .as_ref()
                .unwrap()
                .read_ranges
                .as_ref()
                .unwrap();
            assert!(
                read.iter()
                    .map(|r| r.start)
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
                    <= limit as usize
            );
            assert!(parsed.content.chars().count() <= cap as usize);
        }
    }
}

#[test]
fn later_headers_cannot_evict_an_exception_without_a_competing_fact() {
    let rows = "<row><c><v>项目</v></c><c r='V1'><v>金额</v></c></row>
        <row><c><v>金额单位：万元</v></c></row>
        <row><c><v>退款异常</v></c><c r='V3'><v>888</v></c></row>
        <row><c><v>项目</v></c><c r='V4'><v>数量</v></c></row>
        <row><c><v>数量单位：件</v></c></row>
        <row><c><v>普通</v></c><c r='V6'><v>4</v></c></row>";
    for (chars, count) in [(100, 3), (6000, 3), (100, 6), (6000, 6)] {
        let parsed = preview_rows(rows, chars, count);
        let (line, refs) = units(&parsed).find(|(s, _)| s.contains("888")).unwrap();
        assert_eq!(line, "V3 金额 = 888（A3 退款异常）（金额单位：万元）");
        assert_eq!(
            refs.iter()
                .map(|r| (r.start, r.column_start.unwrap()))
                .collect::<Vec<_>>(),
            [(3, 22), (1, 22), (3, 1), (2, 1)]
        );
        assert_eq!(parsed.content.contains("V6=4"), count == 6 && chars == 6000);
    }
}

#[test]
fn a_new_unit_after_detail_never_reuses_the_old_amount_scope() {
    let rows = "<row><c><v>项目</v></c><c r='V1'><v>金额</v></c></row>
        <row><c><v>金额单位：万元</v></c></row>
        <row><c><v>甲</v></c><c r='V3'><v>12</v></c></row>
        <row><c><v>数量单位：件</v></c></row>
        <row><c><v>合计</v></c><c r='V5'><v>350</v></c></row>";
    for limit in [3, 5] {
        let parsed = preview_rows(rows, 4096, limit);
        let (line, refs) = units(&parsed).find(|(s, _)| s.starts_with("V5 ")).unwrap();
        assert_eq!(line, "V5 = 350（A5 合计）");
        assert!(refs.iter().all(|r| r.start == 5));
        let last = parsed.content.rsplit("## Sheet:").next().unwrap();
        assert!(last.contains("数量单位：件") && !last.contains("万元"));
    }
}

#[test]
fn unidentified_text_is_not_a_column_name_for_a_later_total() {
    let parsed = preview_rows(
        "<row><c><v>甲公司</v></c><c r='V1'><v>未确认</v></c></row>
         <row><c><v>合计</v></c><c r='V2'><v>350</v></c></row>",
        4096,
        2,
    );
    let (line, refs) = units(&parsed).find(|(s, _)| s.starts_with("V2 ")).unwrap();
    assert_eq!(line, "V2 = 350（A2 合计）");
    assert!(refs.iter().all(|r| r.start == 2));
}

#[test]
fn a_new_section_does_not_inherit_blank_column_labels_or_person_identity() {
    for (label, expected) in [("", "列3 = 7"), ("数量", "数量 = 7")] {
        let rows = format!(
            "<row><c><v>姓名</v></c><c><v>数量</v></c><c><v>金额（万元）</v></c></row>
            <row><c><v>甲</v></c><c><v>12</v></c><c><v>860.50</v></c></row>
            <row><c><v>乙</v></c><c><v>8</v></c><c><v>269.25</v></c></row>
            <row><c><v>项目</v></c><c><v>负责人</v></c><c><v>{label}</v></c></row>
            <row><c r='C5'><v>数量单位：件</v></c></row>
            <row><c><v>丙</v></c><c><v>一组</v></c><c><v>7</v></c></row>
            <row><c><v>丁</v></c><c><v>二组</v></c><c><v>7</v></c></row>
            <row><c r='B8'><v>1</v></c><c><v>7</v></c></row>"
        );
        let parsed = preview_rows(&rows, 4096, 8);
        let (summary, ranges) = units(&parsed).find(|(s, _)| s.contains(expected)).unwrap();
        assert!(!summary.contains("万元"));
        assert!(ranges.iter().all(|r| r.start >= 6 && r.end <= 9));
        assert!(!parsed.content.contains("未标姓名"));
        assert!(!parsed.content.contains("金额（万元） = 7"));
    }
}

#[test]
fn amount_rows_are_not_unit_notes_or_implicit_headers() {
    use daily_parsers::contract::ContentUnitKind::{TableRow, Total};
    for (first, label, amount, kind) in [
        (
            "<c><v>项目</v></c><c><v>金额</v></c>",
            "收款单位：甲公司",
            "1275.82",
            TableRow,
        ),
        (
            "<c><v>项目</v></c><c><v>金额</v></c>",
            "付款单位：乙公司",
            "-250.50",
            TableRow,
        ),
        (
            "<c><v>金额单位：万元</v></c>",
            "期末余额",
            "1275.82",
            TableRow,
        ),
        ("<c><v>单位：万元</v></c>", "合计", "77", Total),
    ] {
        let rows =
            format!("<row>{first}</row><row><c><v>{label}</v></c><c><v>{amount}</v></c></row>");
        for cap in [100, 4096] {
            let parsed = preview_rows(&rows, cap, 2);
            let (index, (line, refs)) = units(&parsed)
                .enumerate()
                .find(|(_, (s, _))| s.contains(amount))
                .unwrap();
            assert!(line.contains(label));
            assert_eq!(
                (refs[0].start, refs[0].column_start, refs[0].column_end),
                (2, Some(1), Some(3))
            );
            let audit = parsed.evidence_audit.unwrap();
            assert_eq!(audit.content_units.unwrap()[index].kind, kind);
            assert_eq!(audit.usable_chars, Some(line.chars().count() as u64));
        }
    }
}

#[test]
fn worksheet_gap_stops_old_labels_until_the_next_header() {
    let result = preview_rows(
        "<row><c><v>项目</v></c><c r='V1'><v>金额</v></c></row>
        <row><c><v>金额单位：万元</v></c></row>
        <row><c><v>甲</v></c><c r='V3'><v>10</v></c></row>
        <row><c><v>项目</v></c><c r='V4'><v>数量</v></c><c t='s'><v>7</v></c></row>
        <row><c><v>合计</v></c><c r='V5'><v>88</v></c></row>
        <row><c><v>项目</v></c><c r='V6'><v>数量</v></c></row>
        <row><c><v>合计</v></c><c r='V7'><v>9</v></c></row>",
        4096,
        7,
    );
    assert!(result.truncated);
    let (text, ranges) = units(&result).find(|(s, _)| s.contains("V5")).unwrap();
    assert!(text.contains("88") && !text.contains("金额") && !text.contains("万元"));
    assert!(ranges.iter().all(|r| r.start == 5));
    assert!(units(&result).any(|(s, r)| s.contains("V7 数量 = 9") && r[1].start == 6));
    assert!(result
        .evidence_audit
        .unwrap()
        .read_ranges
        .unwrap()
        .iter()
        .all(|r| r.start != 4));
}

#[test]
fn worksheet_ambiguous_coordinates_isolate_both_copies_only() {
    for conflict in [
        "<row r='2'><c r='A2'><v>bad</v></c><c r='A2'><v>wrong</v></c></row>",
        "<row r='2'><c><v>bad</v></c></row><row r='2'><c><v>wrong</v></c></row>",
    ] {
        let parsed = preview_rows(
            &format!(
                "<row><c><v>Name</v></c><c><v>Amount</v></c></row>{conflict}
            <row r='3'><c><v>valid</v></c><c><v>42</v></c></row>"
            ),
            4096,
            2,
        );
        assert!(parsed.truncated && parsed.content.contains("valid | 42"));
        assert!(!parsed.content.contains("bad") && !parsed.content.contains("wrong"));
        let read = parsed.evidence_audit.unwrap().read_ranges.unwrap();
        assert_eq!(read.iter().map(|r| r.start).collect::<Vec<_>>(), [1, 3]);
    }
}

#[test]
fn worksheet_conflicting_relationship_only_excludes_its_sheet() {
    let dir = tempdir().unwrap();
    let original = dir.path().join("base.xlsx");
    let book = dir.path().join("book.xlsx");
    let file = dir.path().join("conflict.xlsx");
    write_minimal_xlsx(&original);
    edit_member(&original, &book, "xl/workbook.xml", |xml| {
        xml.replace(
            "</sheets>",
            "<sheet name='Good' sheetId='2' r:id='ok'/></sheets>",
        )
    });
    edit_member(&book, &file, "xl/_rels/workbook.xml.rels", |xml| {
        xml.replace(
            "</Relationships>",
            "<Relationship Id='rId1' Target='worksheets/other.xml'/>
            <Relationship Id='ok' Target='worksheets/sheet1.xml'/></Relationships>",
        )
    });
    let result = parse(&rich_request(&file, ParserBackend::RustXlsxBoundedV2)).unwrap();
    assert!(result.truncated && result.content.contains("XLSX strict worker"));
    let ranges = result.evidence_audit.unwrap().read_ranges.unwrap();
    assert_eq!(ranges.len(), 1);
    assert_eq!(ranges[0].label.as_deref(), Some("Good"));
}

#[test]
fn worksheet_first_label_exception_wins_the_last_available_space() {
    let rows = "<row><c><v>项目</v></c><c r='V1'><v>金额</v></c></row>
        <row><c><v>甲</v></c><c r='V2'><v>1</v></c></row>
        <row><c><v>异常</v></c><c r='V3'><v>999</v></c></row>";
    let expected = "# XLSX preview\n## Sheet: Data\nA1=项目 | V1=金额\nV3 金额 = 999（A3 异常）";
    let result = preview_rows(rows, expected.chars().count() as u64, 3);
    assert!(result.truncated);
    assert_eq!(result.content, expected);
    let (_, ranges) = units(&result).last().unwrap();
    assert_eq!(
        ranges
            .iter()
            .map(|r| (r.start, r.column_start.unwrap()))
            .collect::<Vec<_>>(),
        [(3, 22), (1, 22), (3, 1)]
    );
}

#[test]
fn worksheet_zip_normalization_keeps_document_aliases_unambiguous() {
    let dir = tempdir().unwrap();
    let original = rich_fixture("scopes.docx");
    let backend = ParserBackend::RustOfficeOxideV2;
    let expected = parse(&rich_request(&original, backend)).unwrap();
    for name in ["other\\unused.xml", "/word/document.xml"] {
        let path = dir.path().join("alias.docx");
        fs::copy(&original, &path).unwrap();
        let file = File::options().read(true).write(true).open(&path).unwrap();
        let mut package = zip::ZipWriter::new_append(file).unwrap();
        package
            .start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        package.write_all(b"<unused/>").unwrap();
        drop(package.finish().unwrap());
        let parsed = parse(&rich_request(&path, backend));
        if name.starts_with('/') {
            assert_eq!(parsed.unwrap_err().error_code, "PARSER_FAILED");
        } else {
            let actual = parsed.unwrap();
            assert_eq!(actual.content, expected.content);
            assert_eq!(actual.evidence_audit, expected.evidence_audit);
        }
    }
}

#[test]
fn worksheet_last_exception_and_total_fit_both_output_limits() {
    for col in ["B", "V"] {
        let mut body = String::new();
        for i in 1..=640 {
            let label = match i {
                1 => "项目",
                639 => "异常",
                640 => "合计",
                _ => "甲",
            };
            let value = if i == 1 {
                "金额".into()
            } else {
                i.to_string()
            };
            body.push_str(&format!(
                "<row><c><v>{label}</v></c><c r='{col}{i}'><v>{value}</v></c></row>"
            ));
        }
        for cap in [160, 60_000] {
            let parsed = preview_rows(&body, cap, 640);
            assert_eq!(parsed.truncated, cap == 160);
            assert!(parsed.content.chars().count() <= cap as usize);
            for (label, row) in [("异常", 639), ("合计", 640)] {
                assert!(
                    units(&parsed).any(|(s, r)| s.contains(label) && r[0].start == row),
                    "{col} {cap} {label}"
                );
            }
        }
    }
}

#[test]
fn raw_exceptions_and_units_survive_summary_unit_pressure() {
    let dir = tempdir().unwrap();
    let original = dir.path().join("original.xlsx");
    let file = dir.path().join("pressure.xlsx");
    write_minimal_xlsx(&original);
    edit_member(&original, &file, "xl/worksheets/sheet1.xml", |_| {
        let mut xml = String::from(
            "<worksheet><sheetData><row><c><v>金额单位：元</v></c></row>
            <row><c><v>Name</v></c><c><v>Amount</v></c><c><v>状态</v></c></row>",
        );
        // 每组少于 128 个原始位置，确保分组统计会与原始行竞争最后的名额。
        for i in 3..=9988 {
            let state = if i > 9968 { "差异" } else { "正常" };
            xml.push_str(&format!(
                "<row><c><v>人{}</v></c><c><v>{i}</v></c><c><v>{state}</v></c></row>",
                i % 100
            ));
        }
        xml + "</sheetData></worksheet>"
    });
    let mut req = rich_request(&file, ParserBackend::RustXlsxBoundedV2);
    req.parser_limits.excel_max_rows = 9988;
    req.parser_limits.document_excerpt_max_chars = 500_000;
    let parsed = parse(&req).unwrap();
    parsed.validate().unwrap();
    assert!(parsed.content.contains("金额单位：元") && parsed.content.contains("Name | Amount"));
    assert_eq!(parsed.content.matches(" | 差异 |").count(), 20);
    assert!(parsed.content.contains("人88 | 9988 | 差异"));
    assert_eq!(parsed.content.matches(" | 正常 |").count(), 9966);
    assert!(parsed.content.contains("读取窗口统计"));
    assert!(parsed.truncated);
    let audit = parsed.evidence_audit.unwrap();
    assert_eq!(audit.read_ranges.unwrap().len(), 9988);
    assert!(audit
        .content_units
        .as_ref()
        .unwrap()
        .iter()
        .any(|u| u.ranges.iter().any(|r| r.start == 9988)));
    assert_eq!(
        audit.content_units.unwrap().len(),
        daily_parsers::contract::MAX_CONTENT_UNITS
    );
}

#[test]
fn invalid_shared_indices_and_impossible_implicit_rows_are_not_evidence() {
    let dir = tempdir().unwrap();
    let original = dir.path().join("original.xlsx");
    write_minimal_xlsx(&original);
    for (index, rows) in [
        "<row><c t='s'><v>bad-id</v></c></row>",
        "<row><c t='s'><v>7</v></c></row>",
        "<row><c t='s'><v>18446744073709551616</v></c></row>",
        "<row r='1048576'><c><v>1</v></c></row><row><c><v>2</v></c></row>",
    ]
    .into_iter()
    .enumerate()
    {
        let file = dir.path().join(format!("invalid{index}.xlsx"));
        edit_member(&original, &file, "xl/worksheets/sheet1.xml", |_| {
            format!("<worksheet><sheetData>{rows}</sheetData></worksheet>")
        });
        let err = parse(&rich_request(&file, ParserBackend::RustXlsxBoundedV2)).unwrap_err();
        assert_eq!(err.error_code, "PARSER_FAILED");
        assert_eq!(err.backend.as_deref(), Some("rust_xlsx_bounded_v2"));
        assert!(!err.retryable);
    }
}

#[test]
fn implicit_worksheet_positions_follow_the_previous_physical_cell_and_row() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("implicit.xlsx");
    edit_member(
        &rich_fixture("settlement.xlsx"),
        &file,
        "xl/worksheets/sheet6.xml",
        |_| {
            r#"<worksheet><sheetData>
          <row r="1"><c r="U1" t="str"><v>项目</v></c><c r="W1" t="str"><v>实际金额</v></c></row>
          <row><c r="U42" t="str"><v>结项</v></c><c/><c><v>3127</v></c></row>
          <row/><row><c t="str"><v>尾部</v></c></row>
        </sheetData></worksheet>"#
                .to_string()
        },
    );
    let mut req = rich_request(&file, ParserBackend::RustXlsxBoundedV2);
    req.parser_limits.excel_max_sheets = 6;
    let parsed = parse(&req).unwrap();
    parsed.validate().unwrap();
    let (line, ranges) = units(&parsed)
        .find(|(s, _)| s.contains("W42=3127"))
        .unwrap();
    assert!(line.contains("U42=结项") && !line.contains("V42"));
    assert!(ranges
        .iter()
        .any(|r| r.start == 42 && r.column_start == Some(23) && r.column_end == Some(24)));
    assert!(units(&parsed).any(|(s, _)| s.contains("A44=尾部")));
}

#[test]
fn inflated_sheet_budget_keeps_complete_rows_and_marks_the_unread_tail() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("bounded.xlsx");
    edit_member(
        &rich_fixture("settlement.xlsx"),
        &file,
        "xl/worksheets/sheet6.xml",
        |_| {
            format!("<worksheet><sheetData><row r=\"1\"><c t=\"str\"><v>项目</v></c></row><row r=\"2\"><c t=\"str\"><v>已读明细</v></c></row><!--{}--><row r=\"508\"><c t=\"str\"><v>未读合计</v></c></row></sheetData></worksheet>", " ".repeat(9*1024*1024))
        },
    );
    let mut req = rich_request(&file, ParserBackend::RustXlsxBoundedV2);
    req.max_file_size_bytes = 16 * 1024 * 1024;
    req.parser_limits.excel_max_sheets = 6;
    let parsed = parse(&req).unwrap();
    parsed.validate().unwrap();
    assert!(
        parsed.truncated
            && parsed.content.contains("已读明细")
            && !parsed.content.contains("未读合计")
    );
    assert!(units(&parsed).all(|(_, rs)| rs.iter().all(|r| r.start != 508)));
}

#[test]
fn chapter_caption_between_two_tables_stays_an_independent_paragraph() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("chapters.docx");
    edit_member(
        &rich_fixture("scopes.docx"),
        &file,
        "word/document.xml",
        |xml| {
            xml.replace("表1 预算", "表1-1 预算")
                .replace("表2 实付", "表1-2 实付")
        },
    );
    let parsed = parse(&rich_request(&file, ParserBackend::RustOfficeOxideV2)).unwrap();
    parsed.validate().unwrap();
    assert!(parsed.truncated);
    assert!(units(&parsed).any(|(t, _)| t.contains("表1-1 预算") && t.contains("本期")));
    assert!(units(&parsed).any(|(t, r)| t.contains("表1-2 实付")
        && r.iter()
            .all(|s| s.unit == daily_parsers::contract::SourceRangeUnit::Paragraph)));
    assert!(units(&parsed).all(|(t, r)| !t.contains("表1-2")
        || !r
            .iter()
            .any(|s| s.unit == daily_parsers::contract::SourceRangeUnit::TableRow)));
}

#[test]
fn cached_chart_percentages_keep_raw_format_and_supported_display_separate() {
    let dir = tempdir().unwrap();
    for (i, (code, value, point_format, display)) in [
        ("0%", "0.25", None, Some("25%")),
        ("0.0%", "-1.25E-2", None, Some("-1.3%")),
        ("General", "0.25", Some("0%"), Some("25%")),
        ("0.00%;[Red](0.00%)", "0.25", None, None),
        ("General", "0.25", None, None),
    ]
    .into_iter()
    .enumerate()
    {
        let file = dir.path().join(format!("format{i}.pptx"));
        edit_member(
            &rich_fixture("delivery.pptx"),
            &file,
            "ppt/charts/chart1.xml",
            |xml| {
                let attr = point_format
                    .map(|f| format!(" formatCode=\"{f}\""))
                    .unwrap_or_default();
                xml.replace(
                    "<c:formatCode>General</c:formatCode>",
                    &format!("<c:formatCode>{code}</c:formatCode>"),
                )
                .replace(
                    "<c:pt idx=\"0\"><c:v>7319",
                    &format!("<c:pt idx=\"0\"{attr}><c:v>{value}"),
                )
            },
        );
        let parsed = parse(&rich_request(&file, ParserBackend::RustOfficeOxideV2)).unwrap();
        parsed.validate().unwrap();
        let (line, _) = units(&parsed)
            .find(|(s, _)| s.contains("第三期") && s.contains("缓存值"))
            .unwrap();
        assert!(
            line.contains(&format!("缓存值 {value}"))
                && line.contains(&format!("缓存格式码 {code}"))
                && line.contains(&format!("格式码 {}", point_format.unwrap_or(code))),
            "{line}"
        );
        if let Some(display) = display {
            assert!(line.contains(&format!("显示值 {display}")), "{line}");
        } else {
            assert!(!line.contains("显示值"), "{line}");
        }
    }
}

#[test]
fn wide_totals_keep_complete_fields_and_one_header_under_a_small_output_budget() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("wide.xlsx");
    edit_member(
        &rich_fixture("settlement.xlsx"),
        &file,
        "xl/worksheets/sheet6.xml",
        |_| {
            let mut xml = String::from("<worksheet><sheetData>");
            for n in 1..=21 {
                xml.push_str(&format!(
                    "<row r=\"{n}\"><c r=\"A{n}\" t=\"str\"><v>{}</v></c>",
                    if n == 1 { "项目" } else { "合计" }
                ));
                for col in b'B'..=b'W' {
                    let col = char::from(col);
                    let text = if n == 1 {
                        format!("{col}金额")
                    } else {
                        n.to_string()
                    };
                    xml.push_str(&format!("<c r=\"{col}{n}\" t=\"str\"><v>{text}</v></c>"));
                }
                xml.push_str("</row>");
            }
            xml.push_str("</sheetData></worksheet>");
            xml
        },
    );
    let mut req = rich_request(&file, ParserBackend::RustXlsxBoundedV2);
    req.parser_limits.excel_max_sheets = 1;
    req.parser_limits.excel_max_rows = 24;
    req.parser_limits.excel_max_columns = 24;
    req.parser_limits.document_excerpt_max_chars = 640;
    let parsed = parse(&req).unwrap();
    parsed.validate().unwrap();
    assert!(parsed.truncated && parsed.content.chars().count() <= 640);
    assert_eq!(parsed.content.matches("W1=W金额").count(), 1);
    assert!(units(&parsed).any(|(s, r)| s.contains("B2 B金额 = 2") && r[0].column_start == Some(2)));
}

#[test]
fn positioned_fields_honor_exact_unicode_cost_and_all_four_source_ranges() {
    let dir = tempdir().unwrap();
    let original = dir.path().join("original.xlsx");
    let file = dir.path().join("boundary.xlsx");
    write_minimal_xlsx(&original);
    edit_member(&original, &file, "xl/worksheets/sheet1.xml", |_| {
        "<worksheet><sheetData>
            <row r='1'><c><v>金额单位：万元</v></c></row>
            <row r='2'><c><v>项目</v></c><c r='XFD2'><v>实付金额</v></c></row>
            <row r='1048576'><c><v>合计</v></c><c r='XFD1048576'><v>𠀀|42</v></c></row>
        </sheetData></worksheet>"
            .into()
    });
    let mut req = rich_request(&file, ParserBackend::RustXlsxBoundedV2);
    let expected = "# XLSX preview\n## Sheet: Data\nA1=金额单位：万元\nA2=项目 | XFD2=实付金额\nXFD1048576 实付金额 = 𠀀\\|42（A1048576 合计）（金额单位：万元）";
    req.parser_limits.document_excerpt_max_chars = expected.chars().count() as u64;
    let full = parse(&req).unwrap();
    full.validate().unwrap();
    assert_eq!(full.content, expected);
    assert!(!full.truncated);
    let (_, ranges) = units(&full).last().unwrap();
    let positions = ranges
        .iter()
        .map(|r| {
            assert_eq!(r.end, r.start + 1);
            assert_eq!(r.label.as_deref(), Some("Data"));
            assert_eq!(r.column_end, Some(r.column_start.unwrap() + 1));
            (r.start, r.column_start.unwrap())
        })
        .collect::<Vec<_>>();
    assert_eq!(
        positions,
        [(1048576, 16384), (2, 16384), (1048576, 1), (1, 1)]
    );

    req.parser_limits.document_excerpt_max_chars -= 1;
    let limited = parse(&req).unwrap();
    limited.validate().unwrap();
    assert!(limited.truncated && limited.content.is_empty());
    assert_eq!(
        limited.evidence_audit.unwrap().read_ranges,
        full.evidence_audit.unwrap().read_ranges
    );
}

#[test]
fn aligned_notes_override_ambiguous_scopes_and_expire_at_the_next_header() {
    let dir = tempdir().unwrap();
    let original = dir.path().join("original.xlsx");
    let file = dir.path().join("aligned.xlsx");
    write_minimal_xlsx(&original);
    edit_member(&original, &file, "xl/worksheets/sheet1.xml", |_| {
        "<worksheet><sheetData>
            <row r='1'><c><v>项目</v></c><c r='V1'><v>实付金额</v></c>
                <c r='W1'><v>余额</v></c><c r='X1'><v>数量（台）</v></c><c r='Y1'><v>数量</v></c></row>
            <row r='2'><c><v>金额单位：美元</v></c><c r='V2'><v>金额单位：万元</v></c>
                <c r='X2'><v>单位：箱</v></c><c r='Y2'><v>单位：件</v></c></row>
            <row r='3'><c><v>合计</v></c><c r='V3'><v>80</v></c><c><v>60</v></c>
                <c><v>2</v></c><c><v>3</v></c></row>
            <row r='4'><c><v>项目</v></c><c r='V4'><v>金额</v></c></row>
            <row r='5'><c><v>合计</v></c><c r='V5'><v>99</v></c></row>
        </sheetData></worksheet>".into()
    });
    let parsed = parse(&rich_request(&file, ParserBackend::RustXlsxBoundedV2)).unwrap();
    parsed.validate().unwrap();
    for (prefix, expected) in [
        ("V3 ", Some(("金额单位：万元", 22))),
        ("W3 ", None),
        ("X3 ", None),
        ("Y3 ", Some(("单位：件", 25))),
        ("V5 ", None),
    ] {
        let (line, ranges) = units(&parsed).find(|(s, _)| s.starts_with(prefix)).unwrap();
        let unit = ranges.iter().find(|range| range.start == 2);
        assert_eq!(
            unit.and_then(|r| r.column_start),
            expected.map(|(_, col)| col)
        );
        if let Some((note, _)) = expected {
            assert!(line.contains(note), "{line}");
        } else {
            assert!(!line.contains("单位"), "{line}");
        }
    }
}

#[test]
fn positioned_quantities_and_amounts_keep_separate_unit_scopes() {
    let dir = tempdir().unwrap();
    for (i, (note, amount_attached)) in [("金额单位：万元", true), ("单位：万元", false)]
        .into_iter()
        .enumerate()
    {
        let file = dir.path().join(format!("units{i}.xlsx"));
        edit_member(
            &rich_fixture("settlement.xlsx"),
            &file,
            "xl/worksheets/sheet6.xml",
            |_| {
                format!(
                    r#"<worksheet><sheetData>
         <row r="1"><c r="A1" t="str"><v>{note}</v></c></row>
         <row r="2"><c r="A2" t="str"><v>项目</v></c><c r="V2" t="str"><v>数量（台）</v></c><c r="W2" t="str"><v>实付金额</v></c></row>
         <row r="3"><c r="A3" t="str"><v>合计</v></c><c r="V3"><v>8</v></c><c r="W3"><v>25</v></c></row>
        </sheetData></worksheet>"#
                )
            },
        );
        let parsed = parse(&rich_request(&file, ParserBackend::RustXlsxBoundedV2)).unwrap();
        parsed.validate().unwrap();
        assert!(parsed.content.contains(note));
        let (q, qr) = units(&parsed)
            .find(|(t, _)| t.contains("V3 数量（台） = 8"))
            .unwrap();
        assert!(!q.contains("万元") && qr.iter().all(|r| r.start != 1));
        let (a, ar) = units(&parsed)
            .find(|(t, _)| t.contains("W3 实付金额 = 25"))
            .unwrap();
        assert_eq!(a.contains(note), amount_attached);
        assert_eq!(
            ar.iter().any(|r| r.start == 1 && r.column_start == Some(1)),
            amount_attached
        );
    }
}

#[test]
fn ordinary_numbered_paragraph_is_not_promoted_to_a_table_caption() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("narrative.docx");
    edit_member(
        &rich_fixture("scopes.docx"),
        &file,
        "word/document.xml",
        |xml| {
            xml.replacen("<w:pStyle w:val=\"Caption\"/>", "", 1)
                .replace("表1 预算（万元）", "表1 列出了本期预测")
        },
    );
    let parsed = parse(&rich_request(&file, ParserBackend::RustOfficeOxideV2)).unwrap();
    assert!(parsed.content.contains("表1 列出了本期预测"));
    assert!(units(&parsed).all(|(s, _)| !(s.contains("本期预测") && s.contains("| 本期 | 12 |"))));
}

pub(super) fn write_minimal_xlsx(path: &std::path::Path) {
    let file = File::create(path).expect("xlsx fixture should be creatable");
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    for (name, body) in [
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"
 xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
 <sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets>
</workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
 <Relationship Id="rId1" Type="worksheet" Target="worksheets/sheet1.xml"/>
</Relationships>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
 <sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>XLSX strict worker</t></is></c></row></sheetData>
</worksheet>"#,
        ),
    ] {
        zip.start_file(name, options)
            .expect("zip entry should start");
        zip.write_all(body.as_bytes())
            .expect("zip entry should be written");
    }
    zip.finish().expect("xlsx fixture should finish");
}
