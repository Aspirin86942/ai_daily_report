use super::types::{
    part_ranges, prose_segments, ranges_for, splittable_prose, uncovered_ranges, AllocatedExcerpt,
    ExcerptInput, Piece,
};
use daily_parsers::contract::{
    ContentUnit, ParsedContentAudit, SourceRange, SourceRangeUnit, MAX_AUDIT_BYTES,
    MAX_CONTENT_UNITS,
};
use std::collections::HashSet;

pub(crate) fn range_spans(ranges: &[SourceRange], unit: SourceRangeUnit) -> Vec<(u64, u64)> {
    ranges
        .iter()
        .filter(|r| r.unit == unit)
        .map(|r| (r.start, r.end))
        .collect()
}

pub(super) fn omitted_text_ranges(
    item: &ExcerptInput,
    truncated: bool,
    emitted: Option<&[SourceRange]>,
) -> Vec<SourceRange> {
    let mut gaps = Vec::new();
    if !(truncated || item.truncated)
        || !matches!(item.extension, ".txt" | ".md" | ".log" | ".csv" | ".json")
    {
        return gaps;
    }
    let Some(read) = item
        .evidence_audit
        .and_then(|audit| audit.read_ranges.as_deref())
    else {
        return gaps;
    };
    let mut bytes = range_spans(read, SourceRangeUnit::Byte);
    bytes.sort_unstable_by_key(|&(start, _)| start);
    if !bytes.is_empty() {
        range_gaps(
            0,
            item.size_bytes,
            SourceRangeUnit::Byte,
            "unread",
            bytes.iter().copied(),
            &mut gaps,
        );
    }
    // CSV 记录与 JSON 片段没有可逆的字符到文件字节映射，只按实读窗口计算未读范围。
    if let Some(emitted) = emitted.filter(|_| !matches!(item.extension, ".csv" | ".json")) {
        let chars = read.iter().find(|r| r.unit == SourceRangeUnit::TextChar);
        let unit = chars.map_or(SourceRangeUnit::Byte, |r| r.unit);
        let mut spans = range_spans(emitted, unit);
        spans.sort_unstable();
        // Without character extents we cannot translate text positions into bytes.
        if !spans.is_empty() || emitted.is_empty() {
            let read_windows = chars.map_or(bytes, |r| vec![(r.start, r.end)]);
            for (start, end) in read_windows {
                range_gaps(
                    start,
                    end,
                    unit,
                    "not_excerpted",
                    spans.iter().copied(),
                    &mut gaps,
                );
            }
        }
    }
    gaps
}

pub(in crate::scan) fn range_gaps(
    start: u64,
    end: u64,
    unit: SourceRangeUnit,
    label: &str,
    covered: impl IntoIterator<Item = (u64, u64)>,
    gaps: &mut Vec<SourceRange>,
) {
    let mut at = start;
    for (start, through) in covered {
        if start >= end {
            break;
        }
        if at < start {
            gaps.push(SourceRange::new(unit, at, start, Some(label.into())));
        }
        at = at.max(through);
    }
    if at < end {
        gaps.push(SourceRange::new(unit, at, end, Some(label.into())));
    }
}

// v12 uses four ID bytes to distribute splits between paragraphs. IDs can
// grow beyond that estimate after many splits or collisions with parser IDs.
const SPLIT_ID_ESTIMATE: &str = "s512";

fn encoded_size(value: &impl serde::Serialize) -> usize {
    serde_json::to_vec(value)
        .expect("serializable content audit")
        .len()
}

fn estimated_split_bytes(unit: &ContentUnit) -> usize {
    // Only the generated ID can exceed the estimate. Offsets use the original
    // end positions, and a split repeats at most the original range and label.
    let len = unit.text_end - unit.text_start;
    encoded_size(&ContentUnit {
        unit_id: SPLIT_ID_ESTIMATE.into(),
        text_start: unit.text_end,
        text_end: unit.text_end,
        kind: unit.kind,
        ranges: part_ranges(&unit.ranges, len, len).into_owned(),
    }) + 1
}

fn fit_split_audit(audit: &mut ParsedContentAudit, starts: &mut [usize]) {
    let mut excess = encoded_size(audit).saturating_sub(MAX_AUDIT_BYTES);
    let units = audit.content_units.as_mut().expect("mapped content units");
    // 原文与旁证不能丢。只撤销同一原始单元内的末尾切分，后续原始单元仍各自独立。
    for source_end in (1..starts.len()).rev() {
        while starts[source_end] > starts[source_end - 1] + 1 && excess > 0 {
            let index = starts[source_end] - 1;
            let tail = units.remove(index);
            let previous = &mut units[index - 1];
            let before = encoded_size(previous) + 1 + encoded_size(&tail);
            previous.text_end = tail.text_end;
            if let Some((first, last)) = previous.ranges.first_mut().zip(tail.ranges.first()) {
                first.end = last.end;
            }
            excess = excess.saturating_sub(before - encoded_size(previous));
            for boundary in &mut starts[source_end..] {
                *boundary -= 1;
            }
        }
        if excess == 0 {
            break;
        }
    }
    debug_assert_eq!(excess, 0, "unsplit input was within the audit limit");
}

pub(super) fn full_unit_starts(
    audit: &mut ParsedContentAudit,
    pieces: &[Piece],
    csv: bool,
) -> Vec<usize> {
    let units = audit.content_units.as_deref().unwrap_or_default();
    let mut slots = MAX_CONTENT_UNITS.saturating_sub(units.len());
    let mut long = units.iter().filter(|u| splittable_prose(u)).count();
    if csv || slots == 0 || long == 0 {
        return (0..=units.len()).collect();
    }
    let mut bytes = MAX_AUDIT_BYTES.saturating_sub(encoded_size(audit));
    let mut extra_id_bytes = 0;
    let units = audit.content_units.take().unwrap();
    let ids: HashSet<_> = units.iter().map(|u| u.unit_id.clone()).collect();
    let mut free_ids = (1..)
        .map(|n| format!("s{n}"))
        .filter(|id| !ids.contains(id));
    let mut mapped = Vec::with_capacity(units.len());
    let mut starts = Vec::with_capacity(units.len() + 1);
    for (unit, piece) in units.into_iter().zip(pieces) {
        starts.push(mapped.len());
        if !splittable_prose(&unit) {
            mapped.push(unit);
            continue;
        }
        let share = slots.div_ceil(long);
        long -= 1;
        if share == 0 {
            mapped.push(unit);
            continue;
        }
        let len = unit.text_end - unit.text_start;
        let cost = estimated_split_bytes(&unit);
        let extra = share.min(bytes / cost);
        if extra == 0 {
            mapped.push(unit);
            continue;
        }
        let cuts: Vec<_> = prose_segments(piece.text)
            .skip(1)
            .map(|(start, _)| start)
            .collect();
        // When there are more sentences than audit slots, adjacent sentences stay
        // together. Every original character, including whitespace, belongs to one span.
        let group = (cuts.len() + 1).div_ceil(extra + 1);
        let mut start = 0;
        for end in cuts.into_iter().skip(group - 1).step_by(group).chain([len]) {
            let unit_id = if start == 0 {
                unit.unit_id.clone()
            } else {
                slots -= 1;
                bytes -= cost;
                let id = free_ids.next().expect("bounded source ID set");
                extra_id_bytes += id.len().saturating_sub(SPLIT_ID_ESTIMATE.len());
                id
            };
            mapped.push(ContentUnit {
                unit_id,
                kind: unit.kind,
                text_start: unit.text_start + start,
                text_end: unit.text_start + end,
                ranges: part_ranges(&unit.ranges, start, end).into_owned(),
            });
            start = end;
        }
    }
    starts.push(mapped.len());
    audit.content_units = Some(mapped);
    if extra_id_bytes > bytes {
        fit_split_audit(audit, &mut starts);
    }
    starts
}

impl AllocatedExcerpt {
    pub(super) fn finish(mut self, item: &ExcerptInput, truncated: bool) -> Self {
        self.truncated = truncated;
        if let Some(audit) = &mut self.audit {
            self.units = audit.content_units.take();
            self.read_ranges = audit.read_ranges.take();
        }
        self.ranges = self.units.as_deref().map(ranges_for);
        let emitted = self.ranges.as_deref();
        self.omitted_ranges = omitted_text_ranges(item, truncated, emitted);
        // CSV 的记录号独立于未读字节。日志与普通文本已由窗口补集覆盖，不能重复计算。
        if truncated && (self.omitted_ranges.is_empty() || item.extension == ".csv") {
            if let Some(units) = item
                .evidence_audit
                .and_then(|audit| audit.content_units.as_deref())
            {
                self.omitted_ranges
                    .extend(uncovered_ranges(units, emitted.unwrap_or_default()));
            }
        }
        self
    }
}
