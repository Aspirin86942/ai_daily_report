//! Bounded original positions and logical text units. Ranges are half-open.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

// 为一万条常规记录同时保留内容位置和读取范围，复杂来源仍受字节限制。
pub const MAX_AUDIT_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_CONTENT_UNITS: usize = 10_000;
pub const MAX_READ_RANGES: usize = MAX_CONTENT_UNITS;
pub const MAX_RANGES_PER_UNIT: usize = 128;
pub const MAX_RANGE_LABEL_CHARS: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceRangeUnit {
    PdfPage,
    SheetRow,
    Paragraph,
    TableRow,
    Slide,
    TextChar,
    CsvRecord,
    Byte,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRange {
    pub unit: SourceRangeUnit,
    pub start: u64,
    pub end: u64,
    pub label: Option<String>,
    pub column_start: Option<u64>,
    pub column_end: Option<u64>,
}

impl SourceRange {
    pub fn new(unit: SourceRangeUnit, start: u64, end: u64, label: Option<String>) -> Self {
        Self {
            unit,
            start,
            end,
            label,
            column_start: None,
            column_end: None,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.start >= self.end
            || (!matches!(self.unit, SourceRangeUnit::TextChar | SourceRangeUnit::Byte)
                && self.start == 0)
            || self
                .label
                .as_ref()
                .is_some_and(|label| label.chars().count() > MAX_RANGE_LABEL_CHARS)
        {
            return Err("source range is invalid".to_string());
        }
        match (self.column_start, self.column_end) {
            (None, None) => Ok(()),
            (Some(start), Some(end))
                if start > 0
                    && start < end
                    && matches!(
                        self.unit,
                        SourceRangeUnit::SheetRow | SourceRangeUnit::TableRow
                    ) =>
            {
                Ok(())
            }
            _ => Err("source column range is invalid".to_string()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentUnitKind {
    Heading,
    Paragraph,
    TableHeader,
    TableRow,
    Unit,
    Total,
    Slide,
    Text,
    Placeholder,
}

impl ContentUnitKind {
    pub const fn is_usable(self) -> bool {
        !matches!(
            self,
            Self::Heading | Self::TableHeader | Self::Unit | Self::Placeholder
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContentUnit {
    pub unit_id: String,
    pub kind: ContentUnitKind,
    pub text_start: u64,
    pub text_end: u64,
    pub ranges: Vec<SourceRange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParsedContentAudit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    // A live scan accepts only an absent or explicitly null historical archive field.
    pub archive: Option<()>,
    pub version: u64,
    pub read_ranges: Option<Vec<SourceRange>>,
    pub content_units: Option<Vec<ContentUnit>>,
    pub usable_chars: Option<u64>,
    pub encoding: Option<String>,
    pub detected_format: Option<String>,
}

impl Default for ParsedContentAudit {
    fn default() -> Self {
        Self {
            archive: None,
            version: 1,
            read_ranges: None,
            content_units: None,
            usable_chars: None,
            encoding: None,
            detected_format: None,
        }
    }
}

impl ParsedContentAudit {
    pub fn try_append_units(
        &mut self,
        audit_bytes: &mut usize,
        prefix: char,
        parts: impl IntoIterator<Item = (ContentUnitKind, u64, Vec<SourceRange>)>,
    ) -> bool {
        let (Some(units), Some(mut usable)) = (&mut self.content_units, self.usable_chars) else {
            return false;
        };
        let original = units.len();
        let mut bytes = *audit_bytes;
        for (kind, chars, ranges) in parts {
            let start = units
                .last()
                .map_or(0, |unit| unit.text_end.saturating_add(1));
            if chars == 0
                || chars > u64::MAX - start.max(usable)
                || bytes > MAX_AUDIT_BYTES
                || units.len() >= MAX_CONTENT_UNITS
                || ranges.len() > MAX_RANGES_PER_UNIT
            {
                units.truncate(original);
                return false;
            }
            let unit = ContentUnit {
                unit_id: format!("{prefix}{}", units.len() + 1),
                kind,
                text_start: start,
                text_end: start + chars,
                ranges,
            };
            if kind.is_usable() {
                let next = usable + chars;
                bytes += (next.max(1).ilog10() - usable.max(1).ilog10()) as usize;
                usable = next;
            }
            bytes += serde_json::to_vec(&unit).unwrap().len() + usize::from(!units.is_empty());
            if bytes > MAX_AUDIT_BYTES {
                units.truncate(original);
                return false;
            }
            units.push(unit);
        }
        *audit_bytes = bytes;
        self.usable_chars = Some(usable);
        true
    }

    pub fn validate(&self, content: &str) -> Result<(), String> {
        if self.archive.is_some() {
            return Err("archive artifacts require the archive operation".into());
        }
        let text_chars = content.chars().count() as u64;
        if self.version != 1
            || self.usable_chars.is_some_and(|chars| chars > text_chars)
            || self
                .read_ranges
                .as_ref()
                .is_some_and(|ranges| ranges.len() > MAX_READ_RANGES)
            || self
                .content_units
                .as_ref()
                .is_some_and(|units| units.len() > MAX_CONTENT_UNITS)
            || self.encoding.as_ref().is_some_and(|encoding| {
                !matches!(encoding.as_str(), "utf-8" | "utf-8-sig" | "gb18030")
            })
            || self.detected_format.as_ref().is_some_and(|format| {
                !matches!(
                    format.as_str(),
                    "xls" | "xlsx" | "doc" | "docx" | "ppt" | "pptx" | "pdf" | "text" | "csv"
                )
            })
        {
            return Err("parser audit fields are invalid".to_string());
        }
        for range in self.read_ranges.iter().flatten() {
            range.validate()?;
        }
        let mut identities = HashSet::new();
        let mut previous_end = 0;
        for unit in self.content_units.iter().flatten() {
            if unit.unit_id.is_empty()
                || unit.unit_id.chars().count() > 128
                || !identities.insert(&unit.unit_id)
                || unit.text_start >= unit.text_end
                || unit.text_end > text_chars
                || unit.ranges.len() > MAX_RANGES_PER_UNIT
                || unit.text_start < previous_end
            {
                return Err("parser content unit is invalid".to_string());
            }
            previous_end = unit.text_end;
            for range in &unit.ranges {
                range.validate()?;
            }
        }
        if serde_json::to_vec(self)
            .map_err(|_| "parser audit cannot be encoded")?
            .len()
            > MAX_AUDIT_BYTES
        {
            return Err("parser audit exceeds metadata byte budget".to_string());
        }
        Ok(())
    }
}

/// Builds complete semantic units and their Unicode offsets in the same operation.
pub struct AuditTextBuilder {
    content: String,
    chars: u64,
    max_chars: u64,
    audit: ParsedContentAudit,
    audit_bytes: usize,
    read_array_bytes: usize,
    // 保留原向量的写入顺序，避免每加一行都遍历全部历史位置。
    seen_ranges: HashSet<SourceRange>,
    truncated: bool,
}

impl AuditTextBuilder {
    pub fn new(max_chars: u64, format: &str) -> Self {
        let audit = ParsedContentAudit {
            read_ranges: Some(Vec::new()),
            content_units: Some(Vec::new()),
            usable_chars: Some(0),
            detected_format: Some(format.into()),
            ..Default::default()
        };
        Self {
            content: String::new(),
            chars: 0,
            max_chars,
            audit_bytes: serde_json::to_vec(&audit).unwrap().len(),
            read_array_bytes: 2,
            seen_ranges: HashSet::new(),
            audit,
            truncated: false,
        }
    }

    pub fn set_encoding(&mut self, encoding: &str) {
        let previous = self.audit.encoding.replace(encoding.to_owned());
        self.audit_bytes = self.audit_bytes - serde_json::to_vec(&previous).unwrap().len()
            + serde_json::to_vec(encoding).unwrap().len();
    }

    pub fn read(&mut self, range: SourceRange) {
        let Some(ranges) = self.audit.read_ranges.as_mut() else {
            return;
        };
        if self.seen_ranges.insert(range.clone()) {
            if ranges.len() == MAX_READ_RANGES {
                self.drop_read_ranges();
                return;
            }
            let added = serde_json::to_vec(&range).unwrap().len() + usize::from(!ranges.is_empty());
            self.audit_bytes += added;
            self.read_array_bytes += added;
            ranges.push(range);
        }
        if self.audit_bytes > MAX_AUDIT_BYTES {
            self.drop_read_ranges();
        }
    }

    fn drop_read_ranges(&mut self) {
        // The serialized field changes from the accumulated array to JSON null.
        self.audit_bytes = self.audit_bytes - self.read_array_bytes + 4;
        self.audit.read_ranges = None;
        self.seen_ranges.clear();
    }

    pub fn push(&mut self, text: &str, kind: ContentUnitKind, ranges: Vec<SourceRange>) -> bool {
        self.push_exact(text.trim(), kind, ranges)
    }

    /// Preserve every character of an already selected unit, including empty TSV fields.
    pub fn push_exact(
        &mut self,
        text: &str,
        kind: ContentUnitKind,
        ranges: Vec<SourceRange>,
    ) -> bool {
        if text.is_empty() {
            return true;
        }
        let sep = if self.content.is_empty() { "" } else { "\n" };
        let size = text.chars().count() as u64;
        let end = self.chars + sep.len() as u64 + size;
        if end > self.max_chars
            || !self
                .audit
                .try_append_units(&mut self.audit_bytes, 'u', [(kind, size, ranges)])
        {
            self.truncated = true;
            return false;
        }
        self.content.push_str(sep);
        self.content.push_str(text);
        self.chars = end;
        true
    }

    /// 仅反映写入内容与审计单元时触发的限制。
    pub fn finish(self) -> (String, ParsedContentAudit, bool) {
        self.finish_with_omissions(false)
    }

    /// 读取或选材已省略的部分与输出装不下的单元都会造成覆盖缺口，后续成功不能抵消。
    pub fn finish_with_omissions(mut self, omitted: bool) -> (String, ParsedContentAudit, bool) {
        if self.audit.usable_chars == Some(0) {
            self.content.clear();
            self.audit.content_units = Some(Vec::new());
        }
        (self.content, self.audit, self.truncated || omitted)
    }
}

#[cfg(test)]
mod tests;
