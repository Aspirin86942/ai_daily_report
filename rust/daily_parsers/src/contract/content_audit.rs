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
    fn a_group_at_the_byte_limit_commits_all_units_or_none() {
        let mut builder = AuditTextBuilder::new(100, "xlsx");
        assert!(builder.push("123456789", ContentUnitKind::Text, vec![]));
        // 使用有效的读取位置填充大部分元数据，只留最后一组的边界。
        for row in 1..=10_000 {
            if MAX_AUDIT_BYTES - builder.audit_bytes < 300_000 {
                break;
            }
            builder.read(SourceRange::new(
                SourceRangeUnit::SheetRow,
                row,
                row + 1,
                Some("表".repeat(128)),
            ));
        }
        let original = &builder.audit;
        let mut ranges = vec![
            SourceRange::new(SourceRangeUnit::SheetRow, 1, 2, Some(String::new()));
            MAX_RANGES_PER_UNIT
        ];
        let group = |ranges| {
            [
                (ContentUnitKind::TableHeader, 2, vec![]),
                (ContentUnitKind::Total, 1, ranges),
            ]
        };
        let mut trial = original.clone();
        let mut trial_bytes = builder.audit_bytes;
        assert!(trial.try_append_units(&mut trial_bytes, 'e', group(ranges.clone())));
        let mut spare = MAX_AUDIT_BYTES - trial_bytes;
        for range in &mut ranges {
            let escaped = (spare / 6).min(MAX_RANGE_LABEL_CHARS - 6);
            spare -= 6 * escaped;
            let plain = spare.min(5);
            spare -= plain;
            range.label = Some("\u{1}".repeat(escaped) + &"x".repeat(plain));
        }
        assert_eq!(spare, 0);
        let mut over = ranges.clone();
        over[0].label.as_mut().unwrap().push('x');
        let mut audit = original.clone();
        let mut bytes = builder.audit_bytes;
        assert!(!audit.try_append_units(&mut bytes, 'e', group(over)));
        assert_eq!((&audit, bytes), (original, builder.audit_bytes));
        assert!(audit.try_append_units(&mut bytes, 'e', group(ranges)));
        assert_eq!(bytes, MAX_AUDIT_BYTES);
        assert_eq!(serde_json::to_vec(&audit).unwrap().len(), bytes);
        assert_eq!(audit.usable_chars, Some(10));
        audit.validate("123456789\n表头\n𠮷").unwrap();
        let last = &audit.content_units.unwrap()[2];
        assert_eq!(
            (last.unit_id.as_str(), last.text_start, last.text_end),
            ("e3", 13, 14)
        );
    }

    #[test]
    fn invalid_group_lengths_cannot_overflow_or_leave_partial_units() {
        let mut builder = AuditTextBuilder::new(100, "text");
        assert!(builder.push("原始", ContentUnitKind::Text, vec![]));
        let before = builder.audit.clone();
        for (chars, initial) in [
            (0, builder.audit_bytes),
            (u64::MAX, builder.audit_bytes),
            (1, usize::MAX),
        ] {
            let mut bytes = initial;
            let parts = [
                (ContentUnitKind::Heading, 1, vec![]),
                (ContentUnitKind::Text, chars, vec![]),
            ];
            assert!(!builder.audit.try_append_units(&mut bytes, 'e', parts));
            assert_eq!(before, builder.audit);
            assert_eq!(initial, bytes);
        }
    }

    #[test]
    fn a_rejected_group_leaves_the_final_unit_slot_free() {
        let mut builder = AuditTextBuilder::new(30_000, "text");
        for _ in 1..MAX_CONTENT_UNITS {
            assert!(builder.push("甲", ContentUnitKind::Text, vec![]));
        }
        let prior = builder.audit.clone();
        let parts = [
            (ContentUnitKind::Heading, 1, vec![]),
            (ContentUnitKind::Text, 1, vec![]),
        ];
        assert!(!builder
            .audit
            .try_append_units(&mut builder.audit_bytes, 'e', parts));
        assert_eq!(builder.audit, prior);
        assert!(builder.push("乙", ContentUnitKind::Text, vec![]));
        assert!(!builder.push("丙", ContentUnitKind::Text, vec![]));
        assert_eq!(
            builder.audit_bytes,
            serde_json::to_vec(&builder.audit).unwrap().len()
        );
        let (text, audit, truncated) = builder.finish();
        audit.validate(&text).unwrap();
        assert!(truncated && text.ends_with("甲\n乙"));
        assert_eq!(
            audit.content_units.unwrap().last().unwrap().unit_id,
            "u10000"
        );
    }

    #[test]
    fn incremental_audit_size_matches_serialized_ranges_and_units() {
        let mut builder = AuditTextBuilder::new(30_000, "xlsx");
        for page in 1..=10_001 {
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
            if page == 10_000 {
                assert_eq!(builder.audit.read_ranges.as_ref().unwrap().len(), 10_000);
            }
            if matches!(page, 1 | 2 | 20 | 100 | 512 | 513 | 10_000 | 10_001) {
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
            Some("z".repeat(MAX_AUDIT_BYTES)),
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
