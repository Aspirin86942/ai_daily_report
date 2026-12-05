use super::{fragment, invalid, PersonalReport};
use crate::{
    reports::data::{EvidenceRef, ReportSource},
    ReportError,
};
use daily_parsers::contract::{SourceRange, SourceRangeUnit};
use minijinja::{context, Template, Value};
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
        let refs = self.report.references(source);
        let contexts = block_context(source)?;
        let mut parts = BlockParts {
            source,
            anchor: label.to_ascii_lowercase(),
            seen: &mut self.seen,
            complete: self.complete,
            dedup_shared: self.dedup_shared,
            parts: Vec::new(),
        };
        let path = source.relative_path.as_deref().unwrap_or("");
        if !contexts.is_empty() {
            let visible = context_visible(refs);
            for context in contexts.into_iter().filter(|c| visible(c.text)) {
                let shared = self
                    .headings
                    .get(&(path, context.text.trim()))
                    .and_then(Option::as_deref);
                parts.add("表头、标题或单位", context.text, &context.ranges, shared);
            }
        }
        for reference in refs {
            let kind = match reference.side.as_str() {
                "before" => "变更前",
                "after" => "变更后",
                _ => "本次读取",
            };
            let printed_at = parts.add(kind, &reference.quote, &reference.ranges, None);
            for line in reference.quote.lines() {
                if let Some(location) = self.headings.get_mut(&(path, line.trim())) {
                    location.get_or_insert_with(|| printed_at.clone());
                }
            }
        }
        if source.source_kind == "user_statement" {
            parts.add("用户陈述", &self.report.user_notes, &[], None);
        }
        let mut view = context! {
            section => "material", label, anchor => &parts.anchor, path => source.relative_path.as_deref(),
            observed => &source.observed_at_utc, unverified => source.unverified(), parts => parts.parts.iter().map(MaterialPart::view).collect::<Vec<_>>(),
        };
        let omitted;
        if self.complete {
            omitted = omitted_ranges(source)?;
            view = context! { omitted => &omitted, ..view };
        }
        let block = fragment(template, view)?;
        if self.complete {
            parts.verify_bounded_block(&block)?;
        }
        Ok(block)
    }
}

struct BlockParts<'a, 'seen> {
    source: &'a ReportSource,
    anchor: String,
    seen: &'seen mut HashMap<&'a str, String>,
    complete: bool,
    dedup_shared: bool,
    parts: Vec<MaterialPart<'a>>,
}

struct MaterialPart<'a> {
    kind: &'static str,
    range: String,
    anchor: String,
    previous: Option<String>,
    text: &'a str,
}

impl MaterialPart<'_> {
    fn view(&self) -> Value {
        context! {kind => self.kind, range => &self.range, anchor => &self.anchor, previous => &self.previous,
        text => if self.previous.is_none() { self.text } else { "" }}
    }

    fn published_in(&self, block: &str) -> bool {
        let literal = match &self.previous {
            Some(prev) => format!("[查看相同原文](#{prev})"),
            None => format!(
                "<a id=\"{}\"></a>\n<pre><code>{}</code></pre>",
                self.anchor,
                crate::reports::source_verbatim(self.text)
            ),
        };
        block.contains(&literal) && block.contains(&crate::reports::markdown_inline(&self.range))
    }
}

impl<'a> BlockParts<'a, '_> {
    fn add(
        &mut self,
        kind: &'static str,
        text: &'a str,
        ranges: &[SourceRange],
        shared: Option<&str>,
    ) -> String {
        let part_anchor = format!("{}-p{}", self.anchor, self.parts.len() + 1);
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
            let metadata = &self.source.coverage_limits["personal"];
            if let (Some(start), Some(end)) = (
                metadata["excerpt_start"].as_u64(),
                metadata["excerpt_end"].as_u64(),
            ) {
                range = format!("摘录字符 [{start}, {end})");
            }
        }
        let previous = previous.map(str::to_owned);
        if self.dedup_shared && previous.is_none() {
            self.seen.insert(text, part_anchor.clone());
        }
        self.parts.push(MaterialPart {
            kind,
            text,
            range,
            anchor: part_anchor,
            previous,
        });
        printed_at
    }

    fn verify_bounded_block(&self, block: &str) -> Result<(), ReportError> {
        let anchor = format!("<a id=\"{}\"></a>", self.anchor);
        if !block.lines().any(|line| line == anchor)
            || self.parts.iter().any(|part| !part.published_in(block))
        {
            return Err(invalid("依据模板缺少原文、位置或引用锚点"));
        }
        Ok(())
    }
}

pub(crate) fn context_visible(refs: &[EvidenceRef]) -> impl Fn(&str) -> bool + '_ {
    let lines: BTreeSet<_> = refs
        .iter()
        .flat_map(|r| r.quote.lines().map(str::trim))
        .collect();
    move |text| !text.lines().all(|line| lines.contains(line.trim()))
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
    struct Group {
        span: SourceRange,
        columns: Vec<(u64, u64)>,
    }
    let mut groups = Vec::<Group>::new();
    for range in ranges {
        let mut span = range.clone();
        let column = span.column_start.take().zip(span.column_end.take());
        span.label = span.label.map(|label| label.replace(['\r', '\n'], " "));
        if let Some(group) = groups.iter_mut().find(|group| group.span == span) {
            group.columns.extend(column);
        } else {
            groups.push(Group {
                span,
                columns: column.into_iter().collect(),
            });
        }
    }
    for group in &mut groups {
        group.columns = merge_spans(std::mem::take(&mut group.columns));
    }
    groups.dedup_by(|next, prev| {
        if next.span.label != prev.span.label
            || next.span.unit != prev.span.unit
            || next.columns != prev.columns
            || next.span.start > prev.span.end
            || prev.span.start > next.span.end
        {
            return false;
        }
        prev.span.start = prev.span.start.min(next.span.start);
        prev.span.end = prev.span.end.max(next.span.end);
        true
    });
    groups
        .into_iter()
        .map(|group| format_range(&group.span, group.columns))
        .collect::<Vec<_>>()
        .join("、")
}

pub(crate) fn range_label(range: &SourceRange) -> String {
    format_range(range, range.column_start.zip(range.column_end))
}

fn format_range(range: &SourceRange, columns: impl IntoIterator<Item = (u64, u64)>) -> String {
    // Stored ranges are half-open. Display page, row and column numbers inclusively.
    let unit = unit_label(range.unit);
    let mut location = match range.unit {
        SourceRangeUnit::TextChar | SourceRangeUnit::Byte => {
            format!("{unit} [{}, {})", range.start, range.end)
        }
        _ => format!("第 {} {unit}", format_positions(range.start, range.end)),
    };
    let cols = columns
        .into_iter()
        .map(|(a, b)| format_positions(a, b))
        .collect::<Vec<_>>()
        .join("、");
    if !cols.is_empty() {
        location.push_str(&format!("，第 {cols} 列"));
    }
    if let Some(label) = &range.label {
        location = format!("{label} · {location}");
    }
    location
}

fn omitted_ranges(source: &ReportSource) -> Result<Vec<String>, ReportError> {
    let raw = &source.coverage_limits["evidence_audit"]["omitted_ranges"];
    let mut groups: Vec<Vec<SourceRange>> = Vec::new();
    for value in raw.as_array().into_iter().flatten() {
        let range = SourceRange::deserialize(value).map_err(|_| invalid("未覆盖范围格式无效"))?;
        range
            .validate()
            .map_err(|_| invalid("未覆盖范围位置无效"))?;
        if let Some(group) = groups
            .iter_mut()
            .find(|group| group[0].label == range.label && group[0].unit == range.unit)
        {
            group.push(range);
        } else {
            groups.push(vec![range]);
        }
    }
    let mut gaps = Vec::new();
    for mut list in groups {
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
