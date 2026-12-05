//! Bounded original positions and logical text units. Ranges are half-open.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const MAX_AUDIT_BYTES: usize = 256 * 1024;
pub const MAX_CONTENT_UNITS: usize = 512;
pub const MAX_READ_RANGES: usize = 512;
pub const MAX_RANGES_PER_UNIT: usize = 128;
pub const MAX_RANGE_LABEL_CHARS: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
                .is_some_and(|ranges| ranges.len() > 10_000)
            || self
                .content_units
                .as_ref()
                .is_some_and(|units| units.len() > 10_000)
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
        if !ranges.contains(&range) {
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
        let units = self.audit.content_units.as_mut().unwrap();
        if self.chars + sep.len() as u64 + size > self.max_chars
            || units.len() >= MAX_CONTENT_UNITS
            || ranges.len() > MAX_RANGES_PER_UNIT
        {
            self.truncated = true;
            return false;
        }
        let start = self.chars + sep.len() as u64;
        let unit = ContentUnit {
            unit_id: format!("u{}", units.len() + 1),
            kind,
            text_start: start,
            text_end: start + size,
            ranges,
        };
        let added = serde_json::to_vec(&unit).unwrap().len() + usize::from(!units.is_empty());
        let previous = self.audit.usable_chars.unwrap();
        let usable = previous + if kind.is_usable() { size } else { 0 };
        let added = added + (usable.max(1).ilog10() - previous.max(1).ilog10()) as usize;
        if self.audit_bytes + added > MAX_AUDIT_BYTES {
            self.truncated = true;
            return false;
        }
        self.audit_bytes += added;
        units.push(unit);
        self.content.push_str(sep);
        self.content.push_str(text);
        self.chars = start + size;
        self.audit.usable_chars = Some(usable);
        true
    }

    pub fn finish(mut self) -> (String, ParsedContentAudit, bool) {
        if self.audit.usable_chars == Some(0) {
            self.content.clear();
            self.audit.content_units = Some(Vec::new());
        }
        (self.content, self.audit, self.truncated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_audit_size_matches_serialized_ranges_and_units() {
        let mut builder = AuditTextBuilder::new(30_000, "xlsx");
        for page in 1..=513 {
            let range = SourceRange::new(
                SourceRangeUnit::SheetRow,
                page,
                page,
                Some("采购\"表".into()),
            );
            builder.read(range.clone());
            builder.read(range.clone());
            if page <= 100 {
                assert!(builder.push("金额为十元", ContentUnitKind::TableRow, vec![range]));
            }
            if matches!(page, 1 | 2 | 20 | 100 | 512 | 513) {
                assert_eq!(
                    builder.audit_bytes,
                    serde_json::to_vec(&builder.audit).unwrap().len()
                );
            }
        }
        assert!(builder.audit.read_ranges.is_none());
        let too_large = SourceRange::new(
            SourceRangeUnit::SheetRow,
            1,
            1,
            Some("z".repeat(256 * 1024)),
        );
        assert!(!builder.push("x", ContentUnitKind::Text, vec![too_large]));
        assert_eq!(
            builder.audit_bytes,
            serde_json::to_vec(&builder.audit).unwrap().len()
        );
    }

    #[test]
    fn exact_units_preserve_tabs_and_reject_oversized_range_lists_atomically() {
        let mut builder = AuditTextBuilder::new(10, "text");
        let range = SourceRange::new(SourceRangeUnit::TextChar, 0, 3, None);
        builder.read(range.clone());
        for encoding in ["utf-8-sig", "utf-8"] {
            builder.set_encoding(encoding);
            assert_eq!(
                builder.audit_bytes,
                serde_json::to_vec(&builder.audit).unwrap().len()
            );
        }
        assert!(builder.push_exact(
            "\t列\t",
            ContentUnitKind::TableRow,
            vec![range.clone(); MAX_RANGES_PER_UNIT]
        ));
        assert!(!builder.push_exact(
            "X",
            ContentUnitKind::Text,
            vec![range.clone(); MAX_RANGES_PER_UNIT + 1]
        ));
        assert!(builder.push(" Y ", ContentUnitKind::Text, vec![range.clone()]));
        let (content, audit, truncated) = builder.finish();
        assert_eq!(content, "\t列\t\nY");
        assert!(truncated);
        assert_eq!(audit.read_ranges, Some(vec![range]));
        assert_eq!(audit.encoding.as_deref(), Some("utf-8"));
        assert_eq!(audit.usable_chars, Some(4));
        let units = audit.content_units.as_ref().unwrap();
        assert_eq!((units[0].text_start, units[0].text_end), (0, 3));
        assert_eq!((units[1].text_start, units[1].text_end), (4, 5));
        audit.validate(&content).unwrap();
    }

    #[test]
    fn original_rows_and_unicode_units_are_bounded() {
        let text = "金额1234.56元𠀀。";
        let range = SourceRange::new(SourceRangeUnit::SheetRow, 2, 3, Some("采购".into()));
        let audit = ParsedContentAudit {
            read_ranges: Some(vec![range.clone()]),
            content_units: Some(vec![ContentUnit {
                unit_id: "row-2".into(),
                kind: ContentUnitKind::TableRow,
                text_start: 0,
                text_end: text.chars().count() as u64,
                ranges: vec![range],
            }]),
            usable_chars: Some(text.chars().count() as u64),
            ..Default::default()
        };
        assert!(audit.validate(text).is_ok());
        assert!(audit.validate("金额1234.56元𠀀").is_err());
        assert!(SourceRange::new(SourceRangeUnit::PdfPage, 0, 1, None)
            .validate()
            .is_err());
    }

    #[test]
    fn unknown_and_verified_empty_ranges_have_different_wire_values() {
        let unknown = ParsedContentAudit::default();
        let empty = ParsedContentAudit {
            read_ranges: Some(vec![]),
            content_units: Some(vec![]),
            usable_chars: Some(0),
            ..Default::default()
        };
        assert!(empty.validate("").is_ok());
        assert_ne!(
            serde_json::to_value(unknown).unwrap(),
            serde_json::to_value(empty).unwrap()
        );
    }
}
