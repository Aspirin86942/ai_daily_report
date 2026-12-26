use super::*;
use serde_json::json;

#[test]
fn xlsx_size_override_is_independent_and_invalidates_the_snapshot() {
    use crate::scan::parse::file_size_limit;
    let normalized = |input| {
        let raw: ScannerSettings = serde_json::from_value(input).unwrap();
        normalize_scanner_settings(&raw, ReportMode::Daily)
    };
    let xlsx = Some(ParserBackend::RustXlsxBoundedV2);
    let legacy = normalized(json!({"max_file_size_mb":80})).unwrap();
    assert_eq!(file_size_limit(&legacy, xlsx), 80 * MIB);
    assert_eq!(
        file_size_limit(&normalized(json!({})).unwrap(), xlsx),
        200 * MIB
    );
    let profile = normalized(json!({"max_file_size_mb":80,"xlsx_max_file_size_mb":200})).unwrap();
    assert_eq!(file_size_limit(&profile, xlsx), 200 * MIB);
    assert_eq!(
        file_size_limit(&profile, Some(ParserBackend::LightTextV2)),
        80 * MIB
    );
    assert_ne!(
        serde_json::to_vec(&SnapshotRules(&profile)).unwrap(),
        serde_json::to_vec(&SnapshotRules(&legacy)).unwrap()
    );
    for invalid in [0, 201] {
        assert!(normalized(json!({"xlsx_max_file_size_mb":invalid})).is_err());
    }
}

#[test]
fn daily_snapshot_rules_preserve_v4_bytes() {
    let mut raw = ScannerSettings {
        max_workers: Some(1),
        ignored_patterns: Some(vec!["~$*".into(), "*.tmp".into()]),
        ..Default::default()
    };
    let mut profile = normalize_scanner_settings(&raw, ReportMode::Daily).unwrap();
    let bytes = serde_json::to_vec(&SnapshotRules(&profile)).unwrap();
    // Captured from the settings element of the v4 snapshot key at 244ebd7.
    profile.parse.excerpt_policy_version = "fair_semantic_v10".into();
    let historical = serde_json::to_vec(&SnapshotRules(&profile)).unwrap();
    assert_ne!(bytes, historical);
    assert_eq!(historical.len(), 1793);
    assert_eq!(
        crate::infra::json::digest(&historical),
        "d00dcb35660e8c41541675a62838798469a9dffa9086258815c30369f671404f"
    );
    raw.max_workers = Some(4);
    let parallel = normalize_scanner_settings(&raw, ReportMode::Daily).unwrap();
    assert_eq!(
        serde_json::to_vec(&SnapshotRules(&parallel)).unwrap(),
        bytes
    );
    raw.ignored_patterns = None;
    let current = normalize_scanner_settings(&raw, ReportMode::Daily).unwrap();
    assert_ne!(serde_json::to_vec(&SnapshotRules(&current)).unwrap(), bytes);
}

#[test]
fn normalization_rejects_invalid_or_colliding_canonical_extensions() {
    let cases = [
        (
            json!({"allowed_extensions": [". "]}),
            "allowed_extensions must be a lowercase extension",
        ),
        (
            json!({"file_timeout_by_extension": {". ": 1}}),
            "file_timeout_by_extension_ms key must be a lowercase extension",
        ),
        (
            json!({"file_timeout_by_extension": {".pdf": 1, ".pdf ": 2}}),
            "file_timeout_by_extension contains duplicate canonical keys",
        ),
    ];
    for (value, message) in cases {
        let raw: ScannerSettings = serde_json::from_value(value).unwrap();
        raw.validate().unwrap();
        assert_eq!(
            normalize_scanner_settings(&raw, ReportMode::Daily).unwrap_err(),
            message
        );
    }
}
