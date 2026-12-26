//! Typed parser input, output and source ranges.
use crate::discovery::{lower_extension, source_version_parts};
use crate::settings::{
    require_range as validate_range, validate_text_window, MAX_DOCUMENT_EXCERPT_CHARS,
    MAX_INPUT_FILE_BYTES, MAX_PDF_PAGES,
};
use crate::settings::{OfficeParseProfile, Validate};
pub use crate::settings::{PdfPageAudit, PdfPageObservation, SourceGuardKind, OCR_RANGE_LABEL};
use serde::{Deserialize, Serialize};
use std::path::Path;

mod content_audit;
pub use content_audit::{
    AuditTextBuilder, ContentUnit, ContentUnitKind, ParsedContentAudit, SourceRange,
    SourceRangeUnit, MAX_AUDIT_BYTES, MAX_CONTENT_UNITS, MAX_RANGES_PER_UNIT,
    MAX_RANGE_LABEL_CHARS, MAX_READ_RANGES,
};

/// 只用于识别表头。正文和来源证据保留包含单位的原单元格。
pub(crate) fn column_label(cell: &str) -> &str {
    cell.split(['(', '（']).next().unwrap_or(cell).trim()
}

// 不同格式分别判断结尾、包含或整格匹配，不能共用同一个行分类器。
pub(crate) const CHINESE_TOTAL_LABELS: &[&str] = &["合计", "小计", "总计", "总额"];

pub const OCR_PAGES_PER_FILE: u64 = 3;
pub const OCR_CHARS_PER_FILE: u64 = 8192;
pub const OCR_TIMEOUT_MS: u64 = 15_000;
pub const OFFICE_CONTENT_MISSING_MESSAGE: &str =
    "Office package contains only metadata and has no document content";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerDiagnostic {
    pub error_code: String,
    pub message: String,
    pub retryable: bool,
    pub stage: String,
    pub file_path: Option<String>,
    pub backend: Option<String>,
}

wire_enum! {
    pub enum ParserBackend {
        LightTextV2 => "light_text_v2",
        RustOfficeOxideV2 => "rust_office_oxide_v2",
        RustXlsxBoundedV2 => "rust_xlsx_bounded_v2",
        RustXlsCalamineV3 => "rust_xls_calamine_v3",
        RustPdfiumV3 => "rust_pdfium_v3",
        RustLegacyOfficeV3 => "rust_legacy_office_v3",
    }
}

wire_enum! {
    pub enum WorkerLane {
        RustCore => "rust_core",
        RustOfficeProcessV3 => "rust_office_process_v3",
        RustOfficeInProcess => "rust_office_in_process",
        RustPdfProcessV3 => "rust_pdf_process_v3",
    }
}

impl ParserBackend {
    pub fn for_extension(extension: &str, legacy_enabled: bool) -> Option<Self> {
        match extension {
            ".txt" | ".md" | ".csv" | ".json" | ".log" => Some(Self::LightTextV2),
            ".docx" | ".pptx" => Some(Self::RustOfficeOxideV2),
            ".xlsx" => Some(Self::RustXlsxBoundedV2),
            ".xls" => Some(Self::RustXlsCalamineV3),
            ".pdf" => Some(Self::RustPdfiumV3),
            ".doc" | ".ppt" if legacy_enabled => Some(Self::RustLegacyOfficeV3),
            _ => None,
        }
    }

    pub fn supports(self, extension: &str) -> bool {
        Self::for_extension(extension, true) == Some(self)
    }

    pub fn for_result(extension: &str, detected: Option<&str>) -> Option<Self> {
        let planned = Self::for_extension(extension, true)?;
        let Some(format) = detected else {
            return Some(planned);
        };
        if planned == Self::LightTextV2 {
            return (format == "text" || (extension == ".csv" && format == "csv"))
                .then_some(planned);
        }
        let actual = Self::for_extension(&format!(".{format}"), true)?;
        (actual.lane() == planned.lane()).then_some(actual)
    }

    pub fn is_legacy_extension(extension: &str) -> bool {
        Self::RustLegacyOfficeV3.supports(extension)
    }

    pub const fn lane(self) -> WorkerLane {
        match self {
            Self::LightTextV2 => WorkerLane::RustCore,
            Self::RustPdfiumV3 => WorkerLane::RustPdfProcessV3,
            _ => WorkerLane::RustOfficeInProcess,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum ParserLimits {
    #[serde(rename = "pdf")]
    Pdf {
        max_pages: u64,
        excerpt_max_chars: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected_pages: Option<Vec<u64>>,
    },
    #[serde(rename = "pdf_image_ocr")]
    PdfImageOcr {
        max_pages: u64,
        excerpt_max_chars: u64,
        selected_pages: Vec<u64>,
    },
}

impl ParserLimits {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Pdf {
                max_pages,
                excerpt_max_chars,
                selected_pages,
            } => {
                validate_range(*max_pages, 1, MAX_PDF_PAGES, "max_pages")?;
                if let Some(pages) = selected_pages {
                    validate_selected_pages(pages, *max_pages)?;
                }
                validate_range(
                    *excerpt_max_chars,
                    1,
                    MAX_DOCUMENT_EXCERPT_CHARS,
                    "excerpt_max_chars",
                )
            }
            Self::PdfImageOcr {
                max_pages,
                excerpt_max_chars,
                selected_pages,
            } => {
                validate_range(*max_pages, 1, OCR_PAGES_PER_FILE, "max_pages")?;
                validate_range(
                    *excerpt_max_chars,
                    1,
                    OCR_CHARS_PER_FILE,
                    "excerpt_max_chars",
                )?;
                validate_selected_pages(selected_pages, *max_pages)
            }
        }
    }
}

pub fn validate_selected_pages(pages: &[u64], max_pages: u64) -> Result<(), String> {
    if pages.is_empty()
        || pages.len() as u64 > max_pages
        || pages.contains(&0)
        || pages.iter().collect::<std::collections::HashSet<_>>().len() != pages.len()
    {
        return Err("invalid PDF selected pages".into());
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParseRequest<L = ParserLimits> {
    pub file_path: String,
    pub file_type: String,
    pub backend: ParserBackend,
    pub remaining_timeout_ms: u64,
    pub max_file_size_bytes: u64,
    pub parser_limits: L,
    pub expected_source_version: String,
}

impl<L> ParseRequest<L> {
    fn validate_route(&self, lane: WorkerLane) -> Result<(), String> {
        validate_absolute_path(&self.file_path, "file_path")?;
        validate_extension(&self.file_type, "file_type")?;
        validate_range(
            self.remaining_timeout_ms,
            1,
            3_600_000,
            "remaining_timeout_ms",
        )?;
        validate_range(
            self.max_file_size_bytes,
            1,
            MAX_INPUT_FILE_BYTES,
            "max_file_size_bytes",
        )?;
        source_version_parts(&self.expected_source_version)
            .ok_or("invalid expected_source_version")?;
        if self.backend.supports(&self.file_type) && self.backend.lane() == lane {
            Ok(())
        } else {
            Err("parse request route is inconsistent".to_string())
        }
    }
}

impl ParseRequest<ParserLimits> {
    pub fn validate(&self) -> Result<(), String> {
        self.validate_route(WorkerLane::RustPdfProcessV3)?;
        self.parser_limits.validate()
    }
}

impl ParseRequest<OfficeParseProfile> {
    pub fn validate(&self) -> Result<(), String> {
        self.validate_route(WorkerLane::RustOfficeInProcess)?;
        if lower_extension(Path::new(&self.file_path)) != self.file_type {
            return Err("Office request does not match the filename".into());
        }
        self.parser_limits.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParseResult {
    pub file_path: String,
    pub file_type: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_audit: Option<ParsedContentAudit>,
    pub parser_backend: ParserBackend,
    pub worker_lane: WorkerLane,
    pub truncated: bool,
    pub duration_ms: u64,
    pub observed_source_version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClassifyStatus {
    TextInParseWindow,
    NoTextInParseWindow,
    Unknown,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClassifyResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_audit: Option<PdfPageAudit>,
    pub status: ClassifyStatus,
    pub page_count: Option<u64>,
    pub result_examined_pages: Option<u64>,
    pub diagnostic: Option<WorkerDiagnostic>,
}

impl ClassifyResult {
    pub fn validate_for_max_pages(&self, max_pages: u64) -> Result<(), String> {
        validate_range(max_pages, 1, MAX_PDF_PAGES, "max_pages")?;
        if let Some(audit) = &self.page_audit {
            audit.validate_counts(self.page_count, self.result_examined_pages)?;
        }
        match self.status {
            ClassifyStatus::TextInParseWindow | ClassifyStatus::NoTextInParseWindow => {
                if self.diagnostic.is_some() {
                    return Err("text/no-text result must not carry a diagnostic".into());
                }
                validate_text_window(
                    self.page_count,
                    self.result_examined_pages,
                    max_pages,
                    self.status == ClassifyStatus::TextInParseWindow,
                )?;
            }
            ClassifyStatus::Unknown | ClassifyStatus::Error => {
                let limit = self.page_count.unwrap_or(max_pages).min(max_pages);
                if self
                    .result_examined_pages
                    .is_some_and(|pages| pages > limit)
                {
                    return Err("typed failure exceeds the request page window".into());
                }
                let retryable = self.status == ClassifyStatus::Unknown;
                if self.diagnostic.as_ref().map(|error| error.retryable) != Some(retryable) {
                    return Err(
                        "PDF failure requires a diagnostic with matching retryability".into(),
                    );
                }
            }
        }
        Ok(())
    }
}

impl ParseResult {
    pub fn detected_format(&self) -> Option<&str> {
        self.evidence_audit.as_ref()?.detected_format.as_deref()
    }

    pub fn matches_route(&self) -> bool {
        ParserBackend::for_result(&self.file_type, self.detected_format())
            == Some(self.parser_backend)
            && self.parser_backend.lane() == self.worker_lane
            && (self.worker_lane != WorkerLane::RustOfficeInProcess
                || lower_extension(Path::new(&self.file_path)) == self.file_type)
    }

    pub fn validate(&self) -> Result<(), String> {
        if let Some(audit) = &self.evidence_audit {
            audit.validate(&self.content)?;
        }
        validate_absolute_path(&self.file_path, "file_path")?;
        validate_extension(&self.file_type, "file_type")?;
        source_version_parts(&self.observed_source_version)
            .ok_or("invalid observed_source_version")?;
        if self.matches_route() {
            Ok(())
        } else {
            Err("parse result route is inconsistent".to_string())
        }
    }
}
fn validate_absolute_path(value: &str, field: &str) -> Result<(), String> {
    if value.len() > 32_767 || (cfg!(windows) && !std::path::Path::new(value).is_absolute()) {
        return Err(format!("{field} must be an absolute path"));
    }
    crate::settings::require_absolute_path(value, field)
}

fn validate_extension(value: &str, field: &str) -> Result<(), String> {
    if value.len() >= 2
        && value.len() <= 32
        && value.starts_with('.')
        && value == value.to_ascii_lowercase()
        && value[1..].bytes().all(|byte| byte.is_ascii_alphanumeric())
    {
        Ok(())
    } else {
        Err(format!("{field} is not a normalized extension"))
    }
}
