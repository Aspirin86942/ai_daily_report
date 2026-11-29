use super::{fragment, invalid, PersonalReport};
use crate::{reports::data::ReportSource, ReportError};
use daily_parsers::contract::{SourceRange, SourceRangeUnit};
use minijinja::{context, Template};
use serde::Deserialize;
use std::collections::{BTreeSet, HashMap};

pub(super) enum MaterialView<'a> {
    Detailed,
    Bounded(&'a str),
}

/// Tracks originals already printed in this attachment, in publication order.
pub(super) struct MaterialRenderer<'a> {
    report: &'a PersonalReport,
    complete: bool,
    dedup_shared: bool,
    seen: HashMap<&'a str, String>,
    headings: HashMap<(&'a str, &'a str), Option<String>>,
}

impl<'a> MaterialRenderer<'a> {
    pub(super) fn new(report: &'a PersonalReport, view: MaterialView<'_>) -> Self {
        let (complete, dedup_shared) = match view {
            MaterialView::Detailed => (false, true),
            // Older frozen templates need each original printed in full.
            MaterialView::Bounded(template) => (true, template.contains("part.previous")),
        };
        let mut headings = HashMap::new();
        if dedup_shared {
            for source in &report.sources {
                let path = source.relative_path.as_deref().unwrap_or("");
                for entry in source.coverage_limits["personal"]["context"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    if let Some(text) = entry["text"].as_str() {
                        headings.insert((path, text.trim()), None);
                    }
                }
            }
        }
        Self {
            report,
            complete,
            dedup_shared,
            seen: HashMap::new(),
            headings,
        }
    }

    pub(super) fn render(
        &mut self,
        template: &Template<'_, '_>,
        source: &'a ReportSource,
        label: &str,
    ) -> Result<String, ReportError> {
        let refs = self
            .report
            .evidence
            .get(&source.source_id)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let contexts = block_context(source)?;
        let mut parts = Vec::new();
        let anchor = label.to_ascii_lowercase();
        let path = source.relative_path.as_deref().unwrap_or("");
        let mut originals = Vec::new();
        let mut add = |kind: &str, text: &'a str, ranges: &[SourceRange], shared: Option<&str>| {
            let part_anchor = format!("{anchor}-p{}", parts.len() + 1);
            let previous = if self.dedup_shared {
                shared.or_else(|| self.seen.get(text).map(String::as_str))
            } else {
                None
            };
            let printed_at = previous.unwrap_or(&part_anchor).to_owned();
            let mut range = if self.complete {
                compact_ranges_label(ranges)
            } else {
                ranges
                    .iter()
                    .map(range_label)
                    .collect::<Vec<_>>()
                    .join("、")
            };
            if range.is_empty() && kind == "本次读取" {
                let metadata = &source.coverage_limits["personal"];
                if let (Some(start), Some(end)) = (
                    metadata["excerpt_start"].as_u64(),
                    metadata["excerpt_end"].as_u64(),
                ) {
                    range = format!("摘录字符 [{start}, {end})");
                }
            }
            parts.push(context! {
                kind, range => &range, anchor => &part_anchor, previous,
                text => if previous.is_none() { text } else { "" },
            });
            if self.complete {
                originals.push((
                    part_anchor.clone(),
                    previous.map(str::to_owned),
                    text,
                    range,
                ));
            }
            if self.dedup_shared && previous.is_none() {
                self.seen.insert(text, part_anchor);
            }
            printed_at
        };
        if !contexts.is_empty() {
            let lines: BTreeSet<_> = refs
                .iter()
                .flat_map(|r| r.quote.lines().map(str::trim))
                .collect();
            for context in contexts {
                if !context.text.lines().all(|line| lines.contains(line.trim())) {
                    let shared = self
                        .headings
                        .get(&(path, context.text.trim()))
                        .and_then(Option::as_deref);
                    add("表头、标题或单位", context.text, &context.ranges, shared);
                }
            }
        }
        for reference in refs {
            let kind = match reference.side.as_str() {
                "before" => "变更前",
                "after" => "变更后",
                _ => "本次读取",
            };
            let printed_at = add(kind, &reference.quote, &reference.ranges, None);
            for line in reference.quote.lines() {
                if let Some(location) = self.headings.get_mut(&(path, line.trim())) {
                    location.get_or_insert_with(|| printed_at.clone());
                }
            }
        }
        if source.source_kind == "user_statement" {
            add("用户陈述", &self.report.user_notes, &[], None);
        }
        let mut view = context! {
            section => "material", label, anchor => &anchor, path => source.relative_path.as_deref(),
            observed => &source.observed_at_utc, unverified => source.unverified(), parts,
        };
        let omitted;
        if self.complete {
            omitted = omitted_ranges(source)?;
            view = context! { omitted => &omitted, ..view };
        }
        let block = fragment(template, view)?;
        if self.complete
            && (!block
                .lines()
                .any(|line| line == format!("<a id=\"{anchor}\"></a>"))
                || originals.into_iter().any(|(part, previous, text, range)| {
                    let body_ok = if let Some(prev) = previous {
                        block.contains(&format!("[查看相同原文](#{prev})"))
                    } else {
                        block.contains(&format!(
                            "<a id=\"{part}\"></a>\n<pre><code>{}</code></pre>",
                            crate::reports::source_verbatim(text)
                        ))
                    };
                    !body_ok || !block.contains(&crate::reports::markdown_inline(&range))
                }))
        {
            return Err(invalid("依据模板缺少原文、位置或引用锚点"));
        }
        Ok(block)
    }
}

#[derive(Deserialize)]
pub(super) struct BlockContext<'a> {
    text: &'a str,
    #[serde(default)]
    ranges: Vec<SourceRange>,
}

pub(super) fn block_context(source: &ReportSource) -> Result<Vec<BlockContext<'_>>, ReportError> {
    let value = &source.coverage_limits["personal"]["context"];
    if value.is_null() {
        return Ok(Vec::new());
    }
    let contexts =
        Vec::<BlockContext<'_>>::deserialize(value).map_err(|_| invalid("材料上下文格式无效"))?;
    if contexts
        .iter()
        .any(|c| c.text.trim().is_empty() || c.ranges.iter().any(|r| r.validate().is_err()))
    {
        return Err(invalid("材料上下文的原文或位置无效"));
    }
    Ok(contexts)
}

fn merge_spans(mut spans: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    spans.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::new();
    for (start, end) in spans {
        if let Some(prev) = merged.last_mut().filter(|prev| start <= prev.1) {
            prev.1 = prev.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    merged
}

fn format_positions(start: u64, end: u64) -> String {
    if end - start == 1 {
        start.to_string()
    } else {
        format!("{start}–{}", end - 1)
    }
}

fn unit_label(unit: SourceRangeUnit) -> &'static str {
    match unit {
        SourceRangeUnit::PdfPage => "页",
        SourceRangeUnit::SheetRow | SourceRangeUnit::TableRow => "行",
        SourceRangeUnit::Paragraph => "段",
        SourceRangeUnit::Slide => "张幻灯片",
        SourceRangeUnit::CsvRecord => "条记录",
        SourceRangeUnit::TextChar => "字符",
        SourceRangeUnit::Byte => "字节",
    }
}

pub(crate) fn compact_ranges_label(ranges: &[SourceRange]) -> String {
    if ranges.is_empty() {
        return String::new();
    }
    struct Group {
        label: Option<String>,
        unit: SourceRangeUnit,
        start: u64,
        end: u64,
        cols: Vec<(u64, u64)>,
    }
    let mut groups: Vec<Group> = Vec::new();
    for r in ranges {
        let label = r
            .label
            .as_deref()
            .map(|text| text.replace(['\r', '\n'], " "));
        if let Some(group) = groups
            .iter_mut()
            .find(|g| g.label == label && g.unit == r.unit && g.start == r.start && g.end == r.end)
        {
            if let (Some(cs), Some(ce)) = (r.column_start, r.column_end) {
                group.cols.push((cs, ce));
            }
        } else {
            let cols = match (r.column_start, r.column_end) {
                (Some(cs), Some(ce)) => vec![(cs, ce)],
                _ => Vec::new(),
            };
            groups.push(Group {
                label,
                unit: r.unit,
                start: r.start,
                end: r.end,
                cols,
            });
        }
    }
    for group in &mut groups {
        group.cols = merge_spans(std::mem::take(&mut group.cols));
    }
    let mut merged: Vec<Group> = Vec::new();
    for group in groups {
        if let Some(prev) = merged.last_mut().filter(|prev| {
            prev.label == group.label
                && prev.unit == group.unit
                && prev.cols == group.cols
                && group.start <= prev.end
                && prev.start <= group.end
        }) {
            prev.start = prev.start.min(group.start);
            prev.end = prev.end.max(group.end);
        } else {
            merged.push(group);
        }
    }
    merged
        .into_iter()
        .map(|g| {
            let unit = unit_label(g.unit);
            let mut location = match g.unit {
                SourceRangeUnit::TextChar | SourceRangeUnit::Byte => {
                    format!("{unit} [{}, {})", g.start, g.end)
                }
                _ => format!("第 {} {unit}", format_positions(g.start, g.end)),
            };
            if !g.cols.is_empty() {
                let cols = g
                    .cols
                    .into_iter()
                    .map(|(cs, ce)| format_positions(cs, ce))
                    .collect::<Vec<_>>()
                    .join("、");
                location.push_str(&format!("，第 {cols} 列"));
            }
            if let Some(label) = g.label {
                location = format!("{label} · {location}");
            }
            location
        })
        .collect::<Vec<_>>()
        .join("、")
}

pub(crate) fn range_label(range: &SourceRange) -> String {
    // Stored ranges are half-open. Display page, row and column numbers inclusively.
    let unit = unit_label(range.unit);
    let mut location = match range.unit {
        SourceRangeUnit::TextChar | SourceRangeUnit::Byte => {
            format!("{unit} [{}, {})", range.start, range.end)
        }
        _ => format!("第 {} {unit}", format_positions(range.start, range.end)),
    };
    if let (Some(start), Some(end)) = (range.column_start, range.column_end) {
        location.push_str(&format!("，第 {} 列", format_positions(start, end)));
    }
    if let Some(label) = &range.label {
        location = format!("{label} · {location}");
    }
    location
}

fn omitted_ranges(source: &ReportSource) -> Result<Vec<String>, ReportError> {
    let raw = &source.coverage_limits["evidence_audit"]["omitted_ranges"];
    let mut parsed = Vec::new();
    for value in raw.as_array().into_iter().flatten() {
        let range = SourceRange::deserialize(value).map_err(|_| invalid("未覆盖范围格式无效"))?;
        range
            .validate()
            .map_err(|_| invalid("未覆盖范围位置无效"))?;
        parsed.push(range);
    }
    let mut groups: Vec<(Option<String>, SourceRangeUnit, Vec<SourceRange>)> = Vec::new();
    for range in parsed {
        if let Some((_, _, list)) = groups
            .iter_mut()
            .find(|(label, unit, _)| *label == range.label && *unit == range.unit)
        {
            list.push(range);
        } else {
            groups.push((range.label.clone(), range.unit, vec![range]));
        }
    }
    let mut gaps = Vec::new();
    for (_, _, mut list) in groups {
        list.sort_by_key(|range| (range.start, range.end));
        let mut merged: Vec<SourceRange> = Vec::new();
        for range in list {
            if let Some(prev) = merged.last_mut().filter(|prev| range.start <= prev.end) {
                prev.end = prev.end.max(range.end);
                if let (Some(cs), Some(ce)) = (range.column_start, range.column_end) {
                    prev.column_start = Some(prev.column_start.map_or(cs, |old| old.min(cs)));
                    prev.column_end = Some(prev.column_end.map_or(ce, |old| old.max(ce)));
                }
            } else {
                merged.push(range);
            }
        }
        for range in merged {
            gaps.push(format!(
                "解析或摘录上限导致未覆盖 · {}",
                range_label(&range)
            ));
        }
    }
    if (source.parse_truncated || source.excerpt_truncated) && gaps.is_empty() {
        gaps.push("解析或摘录达到上限，未覆盖的确切位置未能确认。".into());
    }
    Ok(gaps)
}
