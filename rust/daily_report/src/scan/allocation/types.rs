use daily_parsers::contract::{
    ContentUnit, ContentUnitKind, ParsedContentAudit, SourceRange, SourceRangeUnit,
};
use std::{borrow::Cow, collections::HashSet};
pub(super) const ROUND_TARGET: usize = 512;
pub(in crate::scan) struct ExcerptInput<'a> {
    pub relative_path: &'a str,
    pub file_identity: &'a str,
    pub extension: &'a str,
    pub content: &'a str,
    pub content_chars: usize,
    pub evidence_audit: Option<&'a ParsedContentAudit>,
    pub size_bytes: u64,
    pub truncated: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct AllocatedExcerpt {
    pub text: String,
    pub chars: usize,
    pub blocks: Vec<ExcerptBlock>,
    pub audit: Option<ParsedContentAudit>,
    pub units: Option<Vec<ContentUnit>>,
    pub read_ranges: Option<Vec<SourceRange>>,
    pub ranges: Option<Vec<SourceRange>>,
    pub omitted_ranges: Vec<SourceRange>,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct ExcerptBlock {
    /// Exclusive end in the mapped content units.
    pub end: usize,
    /// Indices of earlier headings, headers and units inherited by this block.
    pub inherited: Vec<usize>,
}

pub(crate) fn ranges_for(units: &[ContentUnit]) -> Vec<SourceRange> {
    let ranges = units.iter().flat_map(|unit| &unit.ranges);
    if ranges.clone().is_sorted_by(|a, b| a.start < b.start) {
        return ranges.cloned().collect();
    }
    uncovered_ranges(units, &[])
}

pub(super) fn uncovered_ranges(units: &[ContentUnit], emitted: &[SourceRange]) -> Vec<SourceRange> {
    fn key(range: &SourceRange) -> impl Eq + std::hash::Hash + '_ {
        (
            std::mem::discriminant(&range.unit),
            range.start,
            range.end,
            &range.label,
            range.column_start,
            range.column_end,
        )
    }
    let mut seen: HashSet<_> = emitted.iter().map(key).collect();
    units
        .iter()
        .flat_map(|unit| &unit.ranges)
        .filter(|range| seen.insert(key(range)))
        .cloned()
        .collect()
}

pub(super) struct Piece<'a> {
    pub(super) source_index: usize,
    pub(super) text: &'a str,
    pub(super) chars: usize,
    pub(super) kind: ContentUnitKind,
    pub(super) ranges: Cow<'a, [SourceRange]>,
}
impl Piece<'_> {
    pub(super) fn mapped(&self, number: usize, start: u64) -> ContentUnit {
        ContentUnit {
            unit_id: format!("e{number}"),
            kind: self.kind,
            text_start: start,
            text_end: start + self.chars as u64,
            ranges: self.ranges.to_vec(),
        }
    }
}

pub(super) fn splittable_prose(unit: &ContentUnit) -> bool {
    unit.text_end.saturating_sub(unit.text_start) > ROUND_TARGET as u64
        && matches!(
            unit.kind,
            ContentUnitKind::Text | ContentUnitKind::Paragraph
        )
        && unit.ranges.len() <= 1
        && unit.ranges.iter().all(|r| match r.unit {
            SourceRangeUnit::TextChar => {
                r.end.checked_sub(r.start) == Some(unit.text_end - unit.text_start)
            }
            SourceRangeUnit::Paragraph | SourceRangeUnit::PdfPage | SourceRangeUnit::Slide => true,
            _ => false,
        })
}

pub(super) fn part_ranges(ranges: &[SourceRange], start: u64, end: u64) -> Cow<'_, [SourceRange]> {
    let Some(range) = ranges
        .first()
        .filter(|r| r.unit == SourceRangeUnit::TextChar)
    else {
        return Cow::Borrowed(ranges);
    };
    let mut part = range.clone();
    part.start += start;
    part.end = range.start + end;
    Cow::Owned(vec![part])
}

pub(super) fn prose_segments(text: &str) -> impl Iterator<Item = (u64, &str)> {
    daily_parsers::text::text_segments(text, true)
        .scan(0, |offset, part| {
            let start = *offset;
            *offset += part.chars().count() as u64;
            Some((start, part))
        })
        .filter(|(_, part)| !part.trim().is_empty())
}

pub(super) fn pieces<'a>(item: &ExcerptInput<'a>, constrained: bool) -> Vec<Piece<'a>> {
    if item
        .evidence_audit
        .as_ref()
        .is_some_and(|a| a.usable_chars == Some(0))
    {
        return vec![];
    }
    let units = item.evidence_audit.and_then(|a| a.content_units.as_deref());
    let unknown = ContentUnit {
        unit_id: String::new(),
        kind: ContentUnitKind::Text,
        text_start: 0,
        text_end: item.content_chars as u64,
        ranges: Vec::new(),
    };
    let mut output = Vec::new();
    // Both the current parser and cache validate these Unicode offsets before allocation.
    let mut offsets = item
        .content
        .char_indices()
        .map(|(i, _)| i)
        .chain([item.content.len()]);
    let (mut position, mut byte) = (0, offsets.next().expect("offset at zero"));
    for (source_index, unit) in units
        .unwrap_or(std::slice::from_ref(&unknown))
        .iter()
        .enumerate()
    {
        let ranges = units.map_or(&[][..], |units| units[source_index].ranges.as_slice());
        if unit.text_start == unit.text_end {
            continue;
        }
        let start = if unit.text_start == position {
            byte
        } else {
            offsets
                .nth((unit.text_start - position - 1) as usize)
                .expect("valid unit start")
        };
        let end = offsets
            .nth((unit.text_end - unit.text_start - 1) as usize)
            .expect("valid unit end");
        let text = &item.content[start..end];
        (position, byte) = (unit.text_end, end);
        let split = constrained
            && !item.extension.eq_ignore_ascii_case(".csv")
            && splittable_prose(unit)
            && !(matches!(item.extension, ".md" | ".txt") && text.contains('\t'));
        if split {
            for (start, part) in prose_segments(text) {
                let trimmed = part.trim_start();
                let start = start + part[..part.len() - trimmed.len()].chars().count() as u64;
                let text = trimmed.trim_end();
                let chars = text.chars().count();
                output.push(Piece {
                    source_index,
                    text,
                    chars,
                    kind: unit.kind,
                    ranges: part_ranges(ranges, start, start + chars as u64),
                });
            }
        } else {
            output.push(Piece {
                source_index,
                chars: (unit.text_end - unit.text_start) as usize,
                text,
                kind: unit.kind,
                ranges: Cow::Borrowed(ranges),
            });
        }
    }
    output
}
