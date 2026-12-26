use super::base::{
    deserialize_optional_non_null, require_extension, require_range, require_relative_path,
    validate_cloud_policy, validate_csv_encodings, validate_extension_timeouts, validate_label,
    validate_values, PdfImageOcrSettings, Validate, MAX_DISCOVERY_SECONDS,
    MAX_DOCUMENT_EXCERPT_CHARS, MAX_DOCX_PARAGRAPHS, MAX_DOCX_TABLES, MAX_DOCX_TABLE_COLUMNS,
    MAX_DOCX_TABLE_ROWS, MAX_EXCEL_SHEETS, MAX_FILE_SECONDS, MAX_INPUT_FILE_BYTES, MAX_PDF_PAGES,
    MAX_PPTX_SLIDES, MAX_SHEET_COLUMNS, MAX_SHEET_ROWS, MAX_TEXT_CHARS, MAX_TEXT_READ_BYTES,
    MAX_WORKERS, MAX_XLSX_FILE_BYTES, MIB,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// ---------------------------------------------------------------------------
// Scanner settings constants and the strict raw settings type. All leaves stay
// optional; Rust normalization owns every default and routing policy.
// ---------------------------------------------------------------------------

pub const ADMISSION_POLICY_VERSION: &str = "budget_refill_v3";
pub const CLASSIFIER_POLICY_VERSION: &str = super::pdf_audit::PDF_TEXT_PRESENCE_V2;

// Every override has the same wire contract: missing uses the profile default,
// explicit null is invalid, and an absent setting is omitted when serializing.
macro_rules! scanner_settings {
    ($($field:ident: $value:ty $(=> [$min:literal, $max:expr])?),* $(,)?) => {
        #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct ScannerSettings {
            $(
                #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_optional_non_null")]
                pub $field: Option<$value>,
            )*
        }

        impl ScannerSettings {
            pub(super) fn validate_limits(&self) -> Result<(), String> {
                $($(
                    if let Some(value) = self.$field {
                        require_range(value, $min, $max, stringify!($field))?;
                    }
                )?)*
                Ok(())
            }
        }
    };
}

scanner_settings! {
    pdf_image_ocr: PdfImageOcrSettings,
    allowed_extensions: Vec<String>,
    ignored_patterns: Vec<String>,
    excluded_dirs: Vec<String>,
    follow_symlinks: bool,
    cloud_files_policy: String,
    max_workers: u64 => [1, MAX_WORKERS],
    max_file_size_mb: u64 => [1, MAX_INPUT_FILE_BYTES / MIB],
    xlsx_max_file_size_mb: u64 => [1, MAX_XLSX_FILE_BYTES / MIB],
    discovery_timeout_seconds: u64 => [1, MAX_DISCOVERY_SECONDS],
    file_timeout_seconds: u64 => [1, MAX_FILE_SECONDS],
    file_timeout_by_extension: BTreeMap<String, u64>,
    total_max_chars: u64 => [1, 10_000_000],
    context_max_chars: u64 => [100_000, 10_000_000],
    excerpt_priority_paths: Vec<String>,
    legacy_office_enabled: bool,
    pptx_include_notes: bool,
    direct_text_max_bytes: u64 => [1, MAX_TEXT_READ_BYTES],
    direct_text_read_bytes: u64 => [1, MAX_TEXT_READ_BYTES],
    log_tail_read_bytes: u64 => [1, MAX_TEXT_READ_BYTES],
    text_excerpt_max_chars: u64 => [1, MAX_TEXT_CHARS],
    excel_max_rows: u64 => [1, MAX_SHEET_ROWS],
    pdf_max_pages: u64 => [1, MAX_PDF_PAGES],
    text_max_chars: u64 => [1, MAX_TEXT_CHARS],
    csv_encodings: Vec<String>,
    excel_max_sheets: u64 => [1, MAX_EXCEL_SHEETS],
    excel_max_columns: u64 => [1, MAX_SHEET_COLUMNS],
    docx_max_paragraphs: u64 => [1, MAX_DOCX_PARAGRAPHS],
    docx_max_tables: u64 => [1, MAX_DOCX_TABLES],
    docx_table_max_rows: u64 => [1, MAX_DOCX_TABLE_ROWS],
    docx_table_max_cols: u64 => [1, MAX_DOCX_TABLE_COLUMNS],
    pptx_max_slides: u64 => [1, MAX_PPTX_SLIDES],
    document_excerpt_max_chars: u64 => [1, MAX_DOCUMENT_EXCERPT_CHARS],
    // 历史汇总配置只参与旧格式读回。现役解析额度改变时不应改写其合法范围。
    summary_excel_max_rows: u64 => [1, 1_048_576],
    summary_pdf_max_pages: u64 => [1, 10_000],
    summary_text_max_chars: u64 => [1, 10_000_000],
    summary_excel_max_sheets: u64 => [1, 1024],
    summary_excel_max_columns: u64 => [1, 16_384],
    summary_docx_max_paragraphs: u64 => [1, 1_000_000],
    summary_docx_max_tables: u64 => [1, 100_000],
    summary_docx_table_max_rows: u64 => [1, 1_048_576],
    summary_docx_table_max_cols: u64 => [1, 16_384],
    summary_pptx_max_slides: u64 => [1, 100_000],
    summary_document_excerpt_max_chars: u64 => [1, 10_000_000],
    max_candidate_files: u64 => [1, 1_000_000],
    max_pdf_text_extractions: u64 => [0, 100_000],
    max_total_pdf_classification_pages: u64 => [0, 10_000_000],
    pdf_classification_timeout_ms: u64 => [100, 60_000],
    total_deadline_ms: u64 => [5_000, 3_600_000],
    worker_max_requests: u64 => [1, 10_000],
    worker_idle_ttl_ms: u64 => [1_000, 600_000],
    worker_rss_limit_bytes: u64 => [67_108_864, 8_589_934_592],
}

impl Validate for ScannerSettings {
    fn validate(&self) -> Result<(), String> {
        if let Some(ocr) = &self.pdf_image_ocr {
            ocr.validate()?;
        }
        if let Some(paths) = &self.excerpt_priority_paths {
            validate_excerpt_priority_paths(paths)?;
        }
        if let Some(encodings) = &self.csv_encodings {
            validate_csv_encodings(encodings)?;
        }
        if let Some(values) = &self.allowed_extensions {
            validate_values(values, "allowed_extensions", false, require_extension)?;
        }
        if let Some(values) = &self.ignored_patterns {
            validate_values(values, "ignored_patterns", false, validate_label)?;
        }
        if let Some(values) = &self.excluded_dirs {
            validate_values(values, "excluded_dirs", false, validate_label)?;
        }
        if let Some(policy) = &self.cloud_files_policy {
            validate_cloud_policy(policy)?;
        }
        if let Some(timeouts) = &self.file_timeout_by_extension {
            validate_extension_timeouts(timeouts, "file_timeout_by_extension", 1)?;
        }
        self.validate_limits()
    }
}

fn validate_excerpt_priority_paths(paths: &[String]) -> Result<(), String> {
    if paths.len() > 4096 {
        return Err("excerpt_priority_paths contains too many items".into());
    }
    for path in paths {
        require_relative_path(path, "excerpt_priority_paths")?;
    }
    Ok(())
}
