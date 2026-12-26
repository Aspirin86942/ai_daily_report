use ai_daily_report::{
    config::AppConfig, run::App, scan::config::normalize_scanner_settings, snapshots::digest,
};
use chrono::Utc;
use daily_parsers::settings::ReportMode;
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs};
use tempfile::TempDir;

fn load(settings: &str) -> (TempDir, AppConfig) {
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path().join("config");
    fs::create_dir(&config_dir).unwrap();
    fs::write(config_dir.join("settings.yaml"), settings).unwrap();
    let config = AppConfig::load_with_env(dir.path(), None, &BTreeMap::new()).unwrap();
    (dir, config)
}

#[test]
fn builtin_limits_and_filename_filters_load() {
    let (_dir, config) = load("paths: {work_dir: work}");
    assert_eq!(config.llm.max_tokens, 2048);
    assert_eq!(config.llm.max_request_utf8_bytes, 160_000);
    assert_eq!(config.retention.snapshot_max_mib, 512);
    assert!(config.scanner.ignored_patterns.is_none());
    let profile = normalize_scanner_settings(&config.scanner, ReportMode::Daily).unwrap();
    assert_eq!(
        profile.discovery.ignored_patterns,
        ["*.key", "*.pem", "*.tmp", ".env*", "~$*"]
    );
}

#[test]
fn cloud_downloads_require_opt_in_and_excel_limits_survive_normalization() {
    use daily_parsers::settings::Validate;
    let (_, local) = load("paths: {work_dir: work}");
    let defaults = normalize_scanner_settings(&local.scanner, ReportMode::Daily).unwrap();
    assert_eq!(defaults.discovery.cloud_files_policy, "local_only");
    assert!(!defaults.discovery.allows_cloud_downloads());
    let (_, configured) = load(
        "paths: {work_dir: work}\nscanner: {cloud_files_policy: on_demand, excel_max_sheets: 16, excel_max_columns: 64}",
    );
    let profile = normalize_scanner_settings(&configured.scanner, ReportMode::Daily).unwrap();
    assert_eq!(profile.discovery.cloud_files_policy, "on_demand");
    assert!(profile.discovery.allows_cloud_downloads());
    assert_eq!(profile.parse.office.excel_max_sheets, 16);
    assert_eq!(profile.parse.office.excel_max_columns, 64);
    profile.discovery.validate().unwrap();
    let mut invalid = configured.scanner;
    invalid.cloud_files_policy = Some("always".into());
    assert!(invalid.validate().is_err());
}

#[test]
fn empty_ignore_list_in_an_overlay_respects_the_existing_merge_mode() {
    let (dir, _) = load("paths: {work_dir: work}\nscanner: {ignored_patterns: ['audit.*']}");
    let filters = |overlay| {
        fs::write(dir.path().join("config/settings.windows.yaml"), overlay).unwrap();
        let config = AppConfig::load_with_env(dir.path(), None, &BTreeMap::new()).unwrap();
        normalize_scanner_settings(&config.scanner, ReportMode::Daily)
            .unwrap()
            .discovery
            .ignored_patterns
    };
    assert_eq!(filters("scanner: {ignored_patterns: []}"), ["audit.*"]);
    assert!(filters("scanner: {dynaconf_merge: false, ignored_patterns: []}").is_empty());
}

#[test]
fn example_loads_large_material_limits_and_preserves_its_scan_scope() {
    let example = include_str!("../../../config/settings.example.yaml");
    let declared: Value = serde_saphyr::from_str(example).unwrap();
    assert!(declared["retention"].get("snapshot_max_mib").is_none());
    assert!(declared["scanner"]
        .as_object()
        .unwrap()
        .keys()
        .all(|key| !key.starts_with("summary_")));

    let (_dir, config) = load(example);
    assert_eq!(config.llm.max_tokens, 8192);
    assert_eq!(config.llm.max_request_utf8_bytes, 1_600_000);
    assert_eq!(config.retention.snapshot_max_mib, 512);
    assert!(config.scanner.ignored_patterns.is_none());
    let profile = normalize_scanner_settings(&config.scanner, ReportMode::Daily).unwrap();
    let office = &profile.parse.office;
    assert_eq!(
        (
            office.excel_max_sheets,
            office.excel_max_rows,
            office.excel_max_columns
        ),
        (24, 30_000, 96)
    );
    assert_eq!(
        (
            office.docx_max_paragraphs,
            office.docx_max_tables,
            office.docx_table_max_rows,
            office.docx_table_max_cols
        ),
        (300, 30, 75, 18)
    );
    assert_eq!(office.pptx_max_slides, 75);
    assert_eq!(profile.max_pdf_text_extractions, 12);
    assert_eq!(profile.parse.pdf.max_pages, 120);
    assert!(
        profile.max_total_pdf_classification_pages
            >= profile.parse.pdf.max_pages * profile.max_pdf_text_extractions
    );
    assert_eq!(profile.parse.text.read_head_bytes, 393_216);
    assert_eq!(profile.parse.text.read_tail_bytes, 393_216);
    assert_eq!(profile.max_candidate_files, 128);
    assert_eq!(profile.execution.max_file_size_bytes, 80 * 1024 * 1024);
    assert_eq!(profile.total_deadline_ms, 120_000);
    assert_eq!(profile.parse.aggregate_max_chars, 1_800_000);
    assert_eq!(profile.parse.text.max_chars, 800_000);
    assert_eq!(profile.parse.text.excerpt_max_chars, 800_000);
    assert_eq!(profile.parse.office.document_excerpt_max_chars, 800_000);
    assert_eq!(profile.parse.pdf.excerpt_max_chars, 800_000);
    assert!(profile.context.global_max_chars >= profile.parse.aggregate_max_chars);
    assert_eq!(
        profile.discovery.allowed_extensions,
        [".csv", ".docx", ".md", ".pdf", ".pptx", ".txt", ".xls", ".xlsx"]
    );
    assert_eq!(
        profile.discovery.excluded_dirs,
        [
            ".git",
            ".uv",
            ".venv",
            "__pycache__",
            "node_modules",
            "target"
        ]
    );
}

#[test]
fn legacy_scanner_settings_preserve_serialized_bytes_and_config_fingerprints() {
    let scanner: Value = serde_json::from_str(include_str!(
        "../../daily_parsers/tests/settings_fixtures/scanner-settings.json"
    ))
    .unwrap();
    // Fixed absolute paths keep the fingerprint independent of the temp directory on both platforms.
    let mut settings = json!({
        "paths": {"work_dir": "//localhost/config-fixture/work"},
        "report": {"notes_dir": "//localhost/config-fixture/notes"},
        "scanner": scanner,
    });
    let (_dir, config) = load(&settings.to_string());
    // Captured with the loader at 45a03663 and the historical fixture containing all 11 summary fields.
    assert_eq!(
        digest(&serde_json::to_vec(&config.scanner).unwrap()),
        "0ea039acecb26b12d281ba5474d19389f47ab76794dd8e1e104cf71c1e444f8b"
    );
    assert_eq!(
        config.fingerprint(false).unwrap(),
        "c4f9d5bd259bc181a703d273369d87b8ed1e672956091a6dd42124cef397a998"
    );
    assert_eq!(
        config.fingerprint(true).unwrap(),
        "b374ea0b2ee193a4bc9f810a3472127b5e66e9ac6ff76642e26f11cb41ee9040"
    );
    settings["scanner"]
        .as_object_mut()
        .unwrap()
        .retain(|key, _| !key.starts_with("summary_"));
    let (_dir, without_summary) = load(&settings.to_string());
    assert_eq!(
        normalize_scanner_settings(&config.scanner, ReportMode::Daily).unwrap(),
        normalize_scanner_settings(&without_summary.scanner, ReportMode::Daily).unwrap()
    );
}

#[test]
fn personal_cache_reservations_keep_one_gib_with_a_small_snapshot_limit() {
    let (_dir, config) = load("paths: {work_dir: work}\nretention: {snapshot_max_mib: 8}");
    assert_eq!(config.retention.snapshot_max_mib, 8);
    let app = App::open(config, Utc::now()).unwrap();
    let quota = &app.processing.as_ref().unwrap().quota;
    let available = quota.available_bytes().unwrap();
    assert_eq!(quota.used_bytes().unwrap() + available, 1024 * 1024 * 1024);
    let _reservation = quota.reserve(available).unwrap();
    assert_eq!(
        quota.reserve(1).err().unwrap().code,
        "PROCESSING_CACHE_FULL"
    );
}
