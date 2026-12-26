use daily_parsers::contract::ParserBackend;
use daily_parsers::settings::{
    ContextProfile, DiscoveryProfile, ExecutionProfile, NormalizedScannerSettings,
    OfficeParseProfile, ParseProfile, PdfParseProfile, ReportMode, ScannerSettings,
    TextParseProfile, Validate, ADMISSION_POLICY_VERSION, CLASSIFIER_POLICY_VERSION,
    DEFAULT_CLOUD_FILES_POLICY,
};
use serde::{ser::SerializeStruct, Serialize, Serializer};
use std::collections::BTreeMap;

const DEFAULT_ALLOWED_EXTENSIONS: &[&str] = &[
    ".xlsx", ".xls", ".pptx", ".pdf", ".txt", ".md", ".docx", ".csv", ".json", ".log",
];
const DEFAULT_IGNORED_PATTERNS: &[&str] = &["~$*", "*.tmp", ".env*", "*.key", "*.pem"];
pub(super) const MIB: u64 = 1024 * 1024;
pub(super) const DEFAULT_MAX_FILE_SIZE_BYTES: u64 = 50 * MIB;
const DEFAULT_WORKER_MEMORY: u64 = 512 * MIB;
const MAX_SCAN_DEADLINE_MS: u64 = 120_000;
pub(super) const MAX_PARSED_FILE_CHARS: u64 = 800_000;

pub(super) fn exceeds_file_chars(content: &str) -> bool {
    // UTF-8 字节数足够小时无需再扫描文本。新解析和缓存命中均按 Unicode 标量计量。
    let limit = MAX_PARSED_FILE_CHARS as usize;
    content.len() > limit && content.chars().count() > limit
}

fn default_worker_count() -> u64 {
    std::thread::available_parallelism().map_or(1, |count| count.get().min(4)) as u64
}

fn scan_deadline_ms(setting: Option<u64>) -> u64 {
    setting
        .unwrap_or(MAX_SCAN_DEADLINE_MS)
        .min(MAX_SCAN_DEADLINE_MS)
}

/// Freeze effective personal scan limits into the configuration before fingerprinting it.
pub(crate) fn apply_personal_limits(raw: &mut ScannerSettings) {
    raw.max_workers.get_or_insert_with(default_worker_count);
    let file_budget = crate::types::MAX_FILE_CHARS as u64;
    raw.total_max_chars = Some(raw.total_max_chars.unwrap_or(file_budget).min(file_budget));
    raw.total_deadline_ms = Some(scan_deadline_ms(raw.total_deadline_ms));
}

pub(super) fn char_budget(profile: &NormalizedScannerSettings) -> u64 {
    (crate::types::MAX_FILE_CHARS as u64)
        .min(profile.parse.aggregate_max_chars)
        .min(profile.context.global_max_chars)
}

/// Merge caller-controlled leaves with the current compiled scanner policy.
/// Routing and backend identities are deliberately not part of
/// the public settings surface.
pub fn normalize_scanner_settings(
    raw: &ScannerSettings,
    report_mode: ReportMode,
) -> Result<NormalizedScannerSettings, String> {
    raw.validate()?;
    if report_mode != ReportMode::Daily {
        return Err("only daily scan profiles are supported".into());
    }
    let worker_memory = raw.worker_rss_limit_bytes.unwrap_or(DEFAULT_WORKER_MEMORY);
    if !cfg!(windows) && worker_memory != DEFAULT_WORKER_MEMORY {
        return Err("an explicit worker_rss_limit_bytes requires Windows Job accounting".into());
    }
    let text_max_chars = raw.text_max_chars.unwrap_or(6_000);
    let document_excerpt_max_chars = raw.document_excerpt_max_chars.unwrap_or(text_max_chars);
    let default_head_bytes = raw.direct_text_max_bytes.unwrap_or(262_144);
    // 未配置独立上下文上限时，不能让旧的 50 万默认值截断已放宽的日报预算。
    let aggregate_max_chars = raw.total_max_chars.unwrap_or(500_000);
    let global_max_chars = raw
        .context_max_chars
        .unwrap_or(aggregate_max_chars.clamp(500_000, crate::types::MAX_FILE_CHARS as u64));
    let max_file_size_bytes = raw
        .max_file_size_mb
        .map_or(DEFAULT_MAX_FILE_SIZE_BYTES, |size| size * MIB);

    let settings = NormalizedScannerSettings {
        report_mode,
        discovery: DiscoveryProfile {
            allowed_extensions: canonical_strings(
                raw.allowed_extensions.as_deref(),
                DEFAULT_ALLOWED_EXTENSIONS,
            ),
            ignored_patterns: canonical_strings(
                raw.ignored_patterns.as_deref(),
                DEFAULT_IGNORED_PATTERNS,
            ),
            excluded_dirs: canonical_strings(raw.excluded_dirs.as_deref(), &[]),
            follow_symlinks: raw.follow_symlinks.unwrap_or(false),
            cloud_files_policy: raw
                .cloud_files_policy
                .clone()
                .unwrap_or_else(|| DEFAULT_CLOUD_FILES_POLICY.into()),
        },
        execution: ExecutionProfile {
            max_workers: raw.max_workers.unwrap_or_else(default_worker_count),
            max_file_size_bytes,
            xlsx_max_file_size_bytes: raw.xlsx_max_file_size_mb.map(|size| size * MIB),
            discovery_timeout_ms: raw.discovery_timeout_seconds.unwrap_or(30) * 1_000,
            file_timeout_ms: raw.file_timeout_seconds.unwrap_or(30) * 1_000,
            file_timeout_by_extension_ms: normalize_timeout_map(
                raw.file_timeout_by_extension.as_ref(),
            )?,
        },
        parse: ParseProfile {
            cache_payload_version: 1,
            excerpt_policy_version: super::allocation::EXCERPT_POLICY_VERSION.into(),
            excerpt_priority_paths: {
                let mut paths: Vec<_> = raw
                    .excerpt_priority_paths
                    .iter()
                    .flatten()
                    .map(|path| path.replace('\\', "/"))
                    .collect();
                paths.sort_unstable();
                paths.dedup();
                paths
            },
            aggregate_max_chars,
            text: TextParseProfile {
                csv_encodings: raw
                    .csv_encodings
                    .clone()
                    .unwrap_or_else(daily_parsers::settings::default_csv_encodings),
                backend: ParserBackend::LightTextV2.as_str().into(),
                read_head_bytes: raw.direct_text_read_bytes.unwrap_or(default_head_bytes),
                read_tail_bytes: raw.log_tail_read_bytes.unwrap_or(262_144),
                max_chars: text_max_chars,
                excerpt_max_chars: raw.text_excerpt_max_chars.unwrap_or(text_max_chars),
            },
            office: OfficeParseProfile {
                primary_backend: ParserBackend::RustOfficeOxideV2.as_str().into(),
                legacy_extensions_enabled: raw.legacy_office_enabled.unwrap_or(false),
                excel_max_sheets: raw.excel_max_sheets.unwrap_or(5),
                excel_max_rows: raw.excel_max_rows.unwrap_or(50),
                excel_max_columns: raw.excel_max_columns.unwrap_or(20),
                docx_max_paragraphs: raw.docx_max_paragraphs.unwrap_or(200),
                docx_max_tables: raw.docx_max_tables.unwrap_or(20),
                docx_table_max_rows: raw.docx_table_max_rows.unwrap_or(50),
                docx_table_max_cols: raw.docx_table_max_cols.unwrap_or(12),
                pptx_max_slides: raw.pptx_max_slides.unwrap_or(50),
                pptx_include_notes: raw.pptx_include_notes.unwrap_or(true),
                document_excerpt_max_chars,
            },
            pdf: PdfParseProfile {
                image_ocr: raw.pdf_image_ocr.filter(|ocr| ocr.enabled),
                selection_policy_version: CLASSIFIER_POLICY_VERSION.to_string(),
                backend: ParserBackend::RustPdfiumV3.as_str().into(),
                max_pages: raw.pdf_max_pages.unwrap_or(5),
                excerpt_max_chars: document_excerpt_max_chars,
            },
        },
        context: ContextProfile { global_max_chars },
        admission_policy_version: ADMISSION_POLICY_VERSION.to_string(),
        classifier_policy_version: CLASSIFIER_POLICY_VERSION.to_string(),
        max_candidate_files: raw.max_candidate_files.unwrap_or(96),
        max_pdf_text_extractions: raw.max_pdf_text_extractions.unwrap_or(8),
        max_total_pdf_classification_pages: raw.max_total_pdf_classification_pages.unwrap_or(80),
        pdf_classification_timeout_ms: raw.pdf_classification_timeout_ms.unwrap_or(2_000),
        total_deadline_ms: scan_deadline_ms(raw.total_deadline_ms),
        worker_max_requests: raw.worker_max_requests.unwrap_or(128),
        worker_idle_ttl_ms: raw.worker_idle_ttl_ms.unwrap_or(30_000),
        worker_rss_limit_bytes: worker_memory,
    };
    // The raw limits and compiled defaults define the budgets. Check the fields
    // whose text normalization can change validity, including extension keys.
    settings.discovery.validate()?;
    settings.execution.validate()?;
    Ok(settings)
}

// The v4 cache hashes the JSON bytes, including its retired context fields and field order.
#[derive(Serialize)]
#[serde(transparent)]
pub(super) struct SnapshotRules<'a>(
    #[serde(with = "SnapshotProfile")] pub &'a NormalizedScannerSettings,
);

#[derive(Serialize)]
#[serde(remote = "NormalizedScannerSettings")]
struct SnapshotProfile {
    report_mode: ReportMode,
    discovery: DiscoveryProfile,
    #[serde(with = "SnapshotExecution")]
    execution: ExecutionProfile,
    parse: ParseProfile,
    #[serde(serialize_with = "snapshot_context")]
    context: ContextProfile,
    admission_policy_version: String,
    classifier_policy_version: String,
    max_candidate_files: u64,
    max_pdf_text_extractions: u64,
    max_total_pdf_classification_pages: u64,
    pdf_classification_timeout_ms: u64,
    total_deadline_ms: u64,
    worker_max_requests: u64,
    worker_idle_ttl_ms: u64,
    worker_rss_limit_bytes: u64,
}

#[derive(Serialize)]
#[serde(remote = "ExecutionProfile")]
struct SnapshotExecution {
    #[serde(getter = "snapshot_workers")]
    max_workers: u64,
    max_file_size_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    xlsx_max_file_size_bytes: Option<u64>,
    discovery_timeout_ms: u64,
    file_timeout_ms: u64,
    file_timeout_by_extension_ms: BTreeMap<String, u64>,
}

fn snapshot_workers(_: &ExecutionProfile) -> u64 {
    1
}

fn snapshot_context<S: Serializer>(
    profile: &ContextProfile,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut context = serializer.serialize_struct("ContextProfile", 8)?;
    context.serialize_field("profile_name", "daily_balanced_v1")?;
    context.serialize_field("global_max_chars", &profile.global_max_chars)?;
    context.serialize_field("per_file_max_chars", &100_000_u64)?;
    context.serialize_field("small_file_max_bytes", &65_536_u64)?;
    context.serialize_field("medium_file_max_bytes", &1_048_576_u64)?;
    context.serialize_field("large_file_max_bytes", &10_485_760_u64)?;
    context.serialize_field("priority_policy_version", "budget_nominal_v2")?;
    context.serialize_field("compression_policy_version", "markdown_context_v2")?;
    context.end()
}

fn canonical_strings(configured: Option<&[String]>, defaults: &[&str]) -> Vec<String> {
    let normalize = |value: &str| value.trim().to_owned();
    let mut values: Vec<_> = match configured {
        Some(values) => values.iter().map(|value| normalize(value)).collect(),
        None => defaults.iter().map(|value| normalize(value)).collect(),
    };
    values.sort_unstable();
    values.dedup();
    values
}

fn normalize_timeout_map(
    configured: Option<&BTreeMap<String, u64>>,
) -> Result<BTreeMap<String, u64>, String> {
    let Some(source) = configured else {
        return Ok(BTreeMap::from([
            (".pdf".into(), 45_000),
            (".xls".into(), 60_000),
            (".xlsx".into(), 60_000),
        ]));
    };
    let normalized: BTreeMap<_, _> = source
        .iter()
        .map(|(extension, seconds)| (extension.trim().to_owned(), seconds * 1_000))
        .collect();
    if normalized.len() != source.len() {
        return Err("file_timeout_by_extension contains duplicate canonical keys".into());
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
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
        let profile =
            normalized(json!({"max_file_size_mb":80,"xlsx_max_file_size_mb":200})).unwrap();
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
}
