use super::*;
use crate::contract::WorkerLane;
use serde::Deserialize;
use serde_json::{json, Value};

#[test]
fn scanner_settings_preserve_raw_serialization() {
    let fixture = include_str!("../settings_fixtures/scanner-settings.json");
    let settings: ScannerSettings = serde_json::from_str(fixture).unwrap();
    settings.validate().unwrap();
    assert_eq!(
        serde_json::to_string_pretty(&settings).unwrap(),
        fixture.trim_end().replace("\r\n", "\n")
    );

    let empty: ScannerSettings = serde_json::from_str("{}").unwrap();
    empty.validate().unwrap();
    assert_eq!(serde_json::to_string(&empty).unwrap(), "{}");
}

#[test]
fn invalid_scanner_settings_are_rejected() {
    #[derive(Deserialize)]
    struct InvalidCases {
        cases: Vec<InvalidCase>,
    }

    #[derive(Deserialize)]
    struct InvalidCase {
        name: String,
        payload: Value,
    }

    let corpus: InvalidCases =
        serde_json::from_str(include_str!("../settings_fixtures/invalid-cases.json")).unwrap();
    for case in corpus.cases {
        let result = serde_json::from_value::<ScannerSettings>(case.payload)
            .map_err(|error| error.to_string())
            .and_then(|settings| settings.validate());
        assert!(result.is_err(), "{} unexpectedly passed", case.name);
    }
}

const DAILY_PROFILE: &str = include_str!("../settings_fixtures/normalized-settings-daily.json");

#[test]
fn timeout_keys_allow_more_than_parser_wire_extensions() {
    // 配置键按字符计且允许连字符等历史写法，不能套用解析请求的 ASCII 语法。
    for (suffix, valid) in [
        (".a-b".to_string(), true),
        (".表".to_string(), true),
        (format!(".{}", "表".repeat(31)), true),
        (format!(".{}", "表".repeat(32)), false),
        (".Xlsx".to_string(), false),
    ] {
        let raw: ScannerSettings = serde_json::from_value(json!({
            "file_timeout_by_extension": { (suffix.clone()): 1 }
        }))
        .unwrap();
        assert_eq!(raw.validate().is_ok(), valid, "{suffix}");
        let mut profile: NormalizedScannerSettings = serde_json::from_str(DAILY_PROFILE).unwrap();
        profile
            .execution
            .file_timeout_by_extension_ms
            .insert(suffix.clone(), 1000);
        assert_eq!(profile.execution.validate().is_ok(), valid, "{suffix}");
    }
}

#[test]
fn raw_and_normalized_limits_agree_at_the_last_allowed_unit() {
    // 独立保留已发布上限，防止两侧同时漂移。转换单位后分别多给 1 MiB 和 1 字节等。
    let profile: Value = serde_json::from_str(DAILY_PROFILE).unwrap();
    let check = |field: &str, limit: u64, path: &str, key: &str, converted: u64| {
        for (extra, expected) in [(0, true), (1, false)] {
            let raw: ScannerSettings =
                serde_json::from_value(json!({ (field): limit + extra })).unwrap();
            assert_eq!(raw.validate().is_ok(), expected, "{field} + {extra}");
            let mut edited = profile.clone();
            edited.pointer_mut(path).unwrap()[key] = json!(converted + extra);
            let normalized: NormalizedScannerSettings = serde_json::from_value(edited).unwrap();
            let valid = normalized
                .execution
                .validate()
                .and_then(|_| normalized.parse.text.validate())
                .and_then(|_| normalized.parse.office.validate());
            assert_eq!(valid.is_ok(), expected, "{path}/{key} + {extra}");
        }
    };
    for (raw, max, key, converted) in [
        ("max_workers", 64, "max_workers", 64),
        (
            "max_file_size_mb",
            4096,
            "max_file_size_bytes",
            4_294_967_296,
        ),
        (
            "xlsx_max_file_size_mb",
            200,
            "xlsx_max_file_size_bytes",
            209_715_200,
        ),
        ("file_timeout_seconds", 3600, "file_timeout_ms", 3_600_000),
        (
            "discovery_timeout_seconds",
            3600,
            "discovery_timeout_ms",
            3_600_000,
        ),
    ] {
        check(raw, max, "/execution", key, converted);
    }
    for (key, max) in [
        ("excel_max_rows", 1_048_576),
        ("excel_max_columns", 16_384),
        ("excel_max_sheets", 1024),
        ("docx_max_paragraphs", 1_000_000),
        ("docx_max_tables", 100_000),
        ("docx_table_max_rows", 1_048_576),
        ("docx_table_max_cols", 16_384),
        ("pptx_max_slides", 100_000),
        ("document_excerpt_max_chars", 10_000_000),
    ] {
        check(key, max, "/parse/office", key, max);
    }
    for (raw, key, max) in [
        ("direct_text_read_bytes", "read_head_bytes", 67_108_864),
        ("log_tail_read_bytes", "read_tail_bytes", 67_108_864),
        ("text_max_chars", "max_chars", 10_000_000),
        ("text_excerpt_max_chars", "excerpt_max_chars", 10_000_000),
    ] {
        check(raw, max, "/parse/text", key, max);
    }
}

#[test]
fn pdf_limits_bound_raw_settings_requests_and_audited_page_counts() {
    for (extra, expected) in [(0, true), (1, false)] {
        let raw = ScannerSettings {
            pdf_max_pages: Some(10_000 + extra),
            ..Default::default()
        };
        assert_eq!(raw.validate().is_ok(), expected);
        let audit = PdfPageAudit {
            policy_version: "pdf_text_presence_v2".into(),
            checked_pages: (1..=10_000 + extra).collect(),
            observations: None,
        };
        assert_eq!(audit.validate().is_ok(), expected);
        for (max_pages, excerpt_max_chars) in [(10_000 + extra, 1), (1, 10_000_000 + extra)] {
            let limits = crate::contract::ParserLimits::Pdf {
                max_pages,
                excerpt_max_chars,
                selected_pages: None,
            };
            assert_eq!(limits.validate().is_ok(), expected);
        }
    }
}

#[test]
fn absent_pdf_policy_keeps_v1_sampling_and_new_profiles_use_v2() {
    let old: PdfParseProfile = serde_json::from_value(json!({
        "backend":"rust_pdfium_v3","max_pages":3,"excerpt_max_chars":128
    }))
    .unwrap();
    assert_eq!(old.selection_policy_version, "pdf_text_presence_v1");
    assert_eq!(
        pdf_sample_pages(20, 3, &old.selection_policy_version),
        [1, 2, 3]
    );
    assert_eq!(CLASSIFIER_POLICY_VERSION, "pdf_text_presence_v2");
    assert_eq!(
        pdf_sample_pages(20, 3, CLASSIFIER_POLICY_VERSION),
        [1, 2, 20]
    );
    assert_eq!(
        pdf_extraction_pages(20, 2, Some(5), None, CLASSIFIER_POLICY_VERSION),
        [5, 20]
    );
}

#[test]
fn retained_normalized_profiles_round_trip() {
    for fixture in [
        DAILY_PROFILE,
        include_str!("../settings_fixtures/normalized-settings-weekly.json"),
        include_str!("../settings_fixtures/normalized-settings-monthly.json"),
    ] {
        let expected: Value = serde_json::from_str(fixture).unwrap();
        let profile: NormalizedScannerSettings = serde_json::from_value(expected.clone()).unwrap();
        profile.discovery.validate().unwrap();
        profile.execution.validate().unwrap();
        profile.parse.text.validate().unwrap();
        profile.parse.office.validate().unwrap();
        assert_eq!(serde_json::to_value(profile).unwrap(), expected);
    }
}

#[test]
fn normalized_profile_rejects_unknown_execution_fields_and_unsorted_extensions() {
    let mut value: Value = serde_json::from_str(DAILY_PROFILE).unwrap();
    value["discovery"]["allowed_extensions"] = json!([".xlsx", ".csv"]);
    let profile: NormalizedScannerSettings = serde_json::from_value(value.clone()).unwrap();
    assert!(profile.discovery.validate().is_err());

    value["execution"]["deprecated_worker_mode"] = json!("legacy");
    assert!(serde_json::from_value::<NormalizedScannerSettings>(value).is_err());
}

#[test]
fn absolute_paths_reject_embedded_nul() {
    assert!(require_absolute_path("C:\\evidence\0hidden.xlsx", "file_path").is_err());
}

#[test]
fn pdf_page_audit_requires_matching_observations_and_complete_image_coverage() {
    let value = json!({
        "policy_version": "pdf_text_presence_v2",
        "checked_pages": [1, 2],
        "observations": [
            { "page": 1, "has_text": false, "has_image": true },
            { "page": 2, "has_text": false, "has_image": true }
        ]
    });
    let mut audit: PdfPageAudit = serde_json::from_value(value.clone()).unwrap();
    audit.validate().unwrap();
    assert_eq!(serde_json::to_value(&audit).unwrap(), value);
    assert!(audit.all_pages_are_images(2));
    assert!(!audit.all_pages_are_images(3));

    audit.observations.as_mut().unwrap()[1].has_image = None;
    assert!(!audit.all_pages_are_images(2));
    audit.checked_pages.swap(0, 1);
    assert!(audit.validate().is_err());
}

#[test]
fn cached_diagnostic_codes_and_refill_rounds_keep_legacy_json() {
    let mut value: Value =
        serde_json::from_str(include_str!("../settings_fixtures/diagnostic.json")).unwrap();
    let diagnostic: Diagnostic = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(serde_json::to_value(diagnostic).unwrap(), value);
    value["stage"] = json!("worker");
    assert!(serde_json::from_value::<Diagnostic>(value).is_err());

    for code in [
        "CACHE_OPEN_FAILED",
        "REQUEST_ID_CONFLICT",
        "PARSE_CACHE_NOT_APPLICABLE_PROJECTED_AS_MISS",
    ] {
        let error_code: ErrorCode = serde_json::from_value(json!(code)).unwrap();
        assert_eq!(serde_json::to_value(error_code).unwrap(), code);
    }

    let value = json!({
        "round": 1,
        "planned_source_count": 2,
        "plan_sha256": "a".repeat(64),
        "candidate_slots_used": 2,
        "classification_pages_held": 3,
        "extraction_slots_used": 1,
        "reserved_chars": 5000,
        "refunded_chars": 600,
        "refunded_classification_pages": 1
    });
    let round: RefillRoundAudit = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(serde_json::to_value(round).unwrap(), value);
}

#[test]
fn worker_lane_labels_match_the_wire_representation() {
    for lane in [
        WorkerLane::RustCore,
        WorkerLane::RustOfficeProcessV3,
        WorkerLane::RustOfficeInProcess,
        WorkerLane::RustPdfProcessV3,
    ] {
        assert_eq!(serde_json::to_value(lane).unwrap(), lane.as_str());
    }

    let guard: crate::contract::SourceGuardKind =
        serde_json::from_str("\"content_sha256_v1\"").unwrap();
    assert_eq!(guard, SourceGuardKind::ContentSha256V1);
}
