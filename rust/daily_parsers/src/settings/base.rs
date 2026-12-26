use serde::de;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceGuardKind {
    WindowsFileIdChangeTimeV1,
    UnixInodeCtimeV1,
    ContentSha256V1,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportMode {
    Daily,
    Weekly,
    Monthly,
}

pub const OCR_BACKEND: &str = "rust_pdfium_ocr_v1";
pub const OCR_RANGE_LABEL: &str = "offline_ocr_unverified";

pub const DEFAULT_CLOUD_FILES_POLICY: &str = "local_only";
pub(super) const CLOUD_ON_DEMAND: &str = "on_demand";

// 只共享同一输入在配置、归一化、解析和缓存之间的硬上限。日报实际配额另行收紧。
pub(super) const MIB: u64 = 1024 * 1024;
pub(super) const MAX_WORKERS: u64 = 64;
pub(super) const MAX_DISCOVERY_SECONDS: u64 = 3600;
pub(super) const MAX_FILE_SECONDS: u64 = 3600;
pub(crate) const MAX_INPUT_FILE_BYTES: u64 = 4096 * MIB;
pub const MAX_XLSX_FILE_BYTES: u64 = 200 * MIB;
pub(super) const MAX_EXCEL_SHEETS: u64 = 1024;
pub(crate) const MAX_SHEET_ROWS: u64 = 1_048_576;
pub(crate) const MAX_SHEET_COLUMNS: u64 = 16_384;
pub(super) const MAX_DOCX_PARAGRAPHS: u64 = 1_000_000;
pub(super) const MAX_DOCX_TABLES: u64 = 100_000;
pub(super) const MAX_DOCX_TABLE_ROWS: u64 = 1_048_576;
pub(super) const MAX_DOCX_TABLE_COLUMNS: u64 = 16_384;
pub(super) const MAX_PPTX_SLIDES: u64 = 100_000;
pub(super) const MAX_TEXT_READ_BYTES: u64 = 64 * MIB;
pub(super) const MAX_TEXT_CHARS: u64 = 10_000_000;
pub(crate) const MAX_DOCUMENT_EXCERPT_CHARS: u64 = 10_000_000;
pub const MAX_PDF_PAGES: u64 = 10_000;

pub trait Validate {
    fn validate(&self) -> Result<(), String>;
}

pub(super) fn validate_cloud_policy(value: &str) -> Result<(), String> {
    match value {
        DEFAULT_CLOUD_FILES_POLICY | CLOUD_ON_DEMAND => Ok(()),
        _ => Err(format!(
            "cloud_files_policy must be {DEFAULT_CLOUD_FILES_POLICY} or {CLOUD_ON_DEMAND}"
        )),
    }
}

pub(super) fn deserialize_optional_non_null<'de, D, T>(
    deserializer: D,
) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)?
        .map(Some)
        .ok_or_else(|| de::Error::custom("explicit null is not allowed"))
}

pub(super) fn require_const(actual: &str, expected: &str, field: &str) -> Result<(), String> {
    if actual == expected {
        Ok(())
    } else {
        Err(format!("{field} must equal {expected}"))
    }
}

pub(super) fn require_non_empty(value: &str, max: usize, field: &str) -> Result<(), String> {
    let length = value.chars().count();
    if (1..=max).contains(&length) {
        Ok(())
    } else {
        Err(format!("{field} length must be 1..={max}"))
    }
}

pub(crate) fn require_range(value: u64, min: u64, max: u64, field: &str) -> Result<(), String> {
    if (min..=max).contains(&value) {
        Ok(())
    } else {
        Err(format!("{field} must be in {min}..={max}"))
    }
}

pub(crate) fn require_absolute_path(value: &str, field: &str) -> Result<(), String> {
    let bytes = value.as_bytes();
    let drive_rooted = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    let absolute = value.starts_with('/') || value.starts_with("\\\\") || drive_rooted;
    if absolute && !value.contains('\0') && value.chars().count() <= 32_767 {
        Ok(())
    } else {
        Err(format!("{field} must be an absolute path"))
    }
}

pub(super) fn require_extension(value: &str, field: &str) -> Result<(), String> {
    let length = value.chars().count();
    let valid = (2..=32).contains(&length)
        && value.starts_with('.')
        && value.chars().skip(1).all(|character| {
            !character.is_ascii_uppercase() && !matches!(character, '\\' | '/' | ':' | '\0')
        });
    if valid {
        Ok(())
    } else {
        Err(format!("{field} must be a lowercase extension"))
    }
}

pub(crate) fn require_source_version(value: &str, field: &str) -> Result<(), String> {
    let Some((mtime, size)) = value
        .strip_prefix("mtime_ns=")
        .and_then(|rest| rest.split_once(":size="))
    else {
        return Err(format!("invalid {field}"));
    };
    if !mtime.is_empty()
        && !size.is_empty()
        && mtime.bytes().all(|byte| byte.is_ascii_digit())
        && size.bytes().all(|byte| byte.is_ascii_digit())
    {
        Ok(())
    } else {
        Err(format!("invalid {field}"))
    }
}

pub(super) fn require_relative_path(value: &str, field: &str) -> Result<(), String> {
    let bytes = value.as_bytes();
    let drive_prefixed = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    let rooted = value.starts_with('/') || value.starts_with('\\') || drive_prefixed;
    let escapes = value.split(['/', '\\']).any(|component| component == "..");
    if !value.is_empty() && value.chars().count() <= 32_767 && !rooted && !escapes {
        Ok(())
    } else {
        Err(format!("{field} must be a safe relative path"))
    }
}

fn require_sorted_unique(values: &[String], field: &str) -> Result<(), String> {
    if values.windows(2).all(|pair| pair[0] < pair[1]) {
        Ok(())
    } else {
        Err(format!("{field} must be sorted and unique"))
    }
}

pub(super) fn validate_values(
    values: &[String],
    field: &str,
    sorted: bool,
    validate: impl Fn(&str, &str) -> Result<(), String>,
) -> Result<(), String> {
    if values.len() > 256 {
        return Err(format!("{field} contains too many items"));
    }
    for value in values {
        validate(value, field)?;
    }
    if sorted {
        require_sorted_unique(values, field)?;
    }
    Ok(())
}

pub(super) fn validate_label(value: &str, field: &str) -> Result<(), String> {
    require_non_empty(value, 1024, field)
}

pub(super) fn validate_extension_timeouts(
    timeouts: &BTreeMap<String, u64>,
    field: &str,
    units_per_second: u64,
) -> Result<(), String> {
    if timeouts.len() > 256 {
        return Err(format!("{field} has too many entries"));
    }
    let key_field = format!("{field} key");
    let value_field = format!("{field} value");
    for (extension, timeout) in timeouts {
        require_extension(extension, &key_field)?;
        require_range(
            *timeout,
            units_per_second,
            MAX_FILE_SECONDS * units_per_second,
            &value_field,
        )?;
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PdfImageOcrSettings {
    pub enabled: bool,
    /// Scan-wide quota, shared by admission and refill waves.
    pub max_files: u64,
    pub max_pages: u64,
}

impl Default for PdfImageOcrSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            max_files: 1,
            max_pages: 3,
        }
    }
}

impl Validate for PdfImageOcrSettings {
    fn validate(&self) -> Result<(), String> {
        require_range(self.max_files, 1, 32, "pdf_image_ocr.max_files")?;
        require_range(self.max_pages, 1, 96, "pdf_image_ocr.max_pages")
    }
}

pub(super) fn validate_csv_encodings(encodings: &[String]) -> Result<(), String> {
    let unique: std::collections::BTreeSet<_> = encodings.iter().collect();
    if encodings.is_empty()
        || encodings.len() > 3
        || unique.len() != encodings.len()
        || encodings
            .iter()
            .any(|value| !matches!(value.as_str(), "utf-8" | "utf-8-sig" | "gb18030"))
    {
        return Err(
            "csv_encodings must be a unique explicit allowlist of utf-8, utf-8-sig, gb18030".into(),
        );
    }
    Ok(())
}
