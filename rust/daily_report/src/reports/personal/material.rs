use super::types::{block_context, fragment, group_index, invalid, literal_search, PersonalReport};
use crate::{
    reports::{
        data::{EvidenceRef, ReportSource},
        template,
    },
    ReportError,
};
use daily_parsers::contract::{SourceRange, SourceRangeUnit};
use minijinja::{context, Template, Value};
use serde::Deserialize;
use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;

// Frozen templates may use the same caption with an escaped unit ID (v5),
// a displayed range (v6), or no detail at all. Keep the suffix verbatim.
const BEFORE: &str = "变更前";
const AFTER: &str = "变更后";
const CURRENT: &str = "本次读取";
const CONTEXT: &str = "表头、标题或单位";
const USER_STATEMENT: &str = "用户陈述";
const ORIGINAL_LINK: &str = "[查看相同原文](#";
pub(crate) const OMISSION_PREFIX: &str = "附件因字节上限省略了";
pub(crate) const SHORT_OMISSION_PREFIX: &str = "省略补充材料 ";

pub(crate) enum CaptionKind {
    Reference,
    Context,
    UserStatement,
}

pub(crate) struct Caption<'a> {
    pub(crate) kind: CaptionKind,
    pub(crate) detail: Option<&'a str>,
}

impl<'a> Caption<'a> {
    pub(crate) fn parse(line: &'a str) -> Option<Self> {
        let (label, detail) = line
            .split_once(" · ")
            .map_or((line, None), |(s, d)| (s, Some(d)));
        let kind = match label {
            BEFORE | AFTER | CURRENT => CaptionKind::Reference,
            CONTEXT => CaptionKind::Context,
            USER_STATEMENT => CaptionKind::UserStatement,
            _ => return None,
        };
        Some(Self { kind, detail })
    }
}

pub(crate) fn original_link(line: &str) -> Option<&str> {
    line.strip_prefix(ORIGINAL_LINK)?.strip_suffix(')')
}

pub(super) enum MaterialView<'a> {
    Detailed,
    Bounded {
        template: &'a str,
        exact_columns: bool,
    },
}

/// Tracks originals already printed in this attachment, in publication order.
pub(super) struct MaterialRenderer<'a> {
    report: &'a PersonalReport,
    exact_columns: Option<bool>,
    dedup_shared: bool,
    seen: HashMap<&'a str, String>,
    headings: HashMap<(&'a str, &'a str), Option<String>>,
}

impl<'a> MaterialRenderer<'a> {
    pub(super) fn new(report: &'a PersonalReport, view: MaterialView<'_>) -> Self {
        let (exact_columns, dedup_shared) = match view {
            MaterialView::Detailed => (None, true),
            // Older frozen templates need each original printed in full.
            MaterialView::Bounded {
                template,
                exact_columns,
            } => (Some(exact_columns), template.contains("part.previous")),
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
            exact_columns,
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
        let anchor = label.to_ascii_lowercase();
        let mut parts = Vec::with_capacity(contexts.len() + refs.len());
        let mut add = |kind, text: &'a str, ranges: &[SourceRange], shared: Option<&str>| {
            let part_anchor = format!("{anchor}-p{}", parts.len() + 1);
            let previous = shared
                .map(str::to_owned)
                .or_else(|| self.seen.get(text).cloned());
            if self.dedup_shared && previous.is_none() {
                self.seen.insert(text, part_anchor.clone());
            }
            let printed_at = previous.as_ref().unwrap_or(&part_anchor).clone();
            parts.push(MaterialPart {
                kind,
                text,
                range: part_range(source, kind, ranges, self.exact_columns.is_some()),
                anchor: part_anchor,
                previous,
            });
            printed_at
        };
        let path = source.relative_path.as_deref().unwrap_or("");
        if !contexts.is_empty() {
            let visible = context_visible(refs);
            for context in contexts.into_iter().filter(|c| visible(c.text)) {
                let shared = self
                    .headings
                    .get(&(path, context.text.trim()))
                    .and_then(Option::as_deref);
                add(CONTEXT, context.text, &context.ranges, shared);
            }
        }
        for reference in refs {
            let kind = match reference.side.as_str() {
                "before" => BEFORE,
                "after" => AFTER,
                _ => CURRENT,
            };
            let printed_at = add(kind, &reference.quote, &reference.ranges, None);
            for line in reference.quote.lines() {
                if let Some(location) = self.headings.get_mut(&(path, line.trim())) {
                    location.get_or_insert_with(|| printed_at.clone());
                }
            }
        }
        if source.source_kind == ReportSource::USER_KIND {
            add(USER_STATEMENT, &self.report.user_notes, &[], None);
        }
        let mut view = context! {
            section => "material", label, anchor => &anchor, path => source.relative_path.as_deref(),
            observed => &source.observed_at_utc, unverified => source.unverified(), parts => parts.iter().map(MaterialPart::view).collect::<Vec<_>>(),
        };
        if let Some(exact_columns) = self.exact_columns {
            let omitted = omitted_ranges(source, exact_columns)?;
            view = context! { omitted, ..view };
        }
        let block = fragment(template, view)?;
        if self.exact_columns.is_some() {
            let anchor = format!("<a id=\"{anchor}\"></a>");
            let mut printed = literal_search(&block);
            if !block.lines().any(|line| line == anchor)
                || parts.iter().any(|part| !part.published_in(&mut printed))
            {
                return Err(invalid("依据模板缺少原文、位置或引用锚点"));
            }
        }
        Ok(block)
    }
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

    fn published_in(&self, printed: &mut impl FnMut(&str) -> bool) -> bool {
        let literal = match &self.previous {
            Some(prev) => format!("{ORIGINAL_LINK}{prev})"),
            None => format!(
                "<a id=\"{}\"></a>\n<pre><code>{}</code></pre>",
                self.anchor,
                template::source_verbatim(self.text)
            ),
        };
        printed(&template::markdown_inline(&self.range)) && printed(&literal)
    }
}

fn part_range(source: &ReportSource, kind: &str, ranges: &[SourceRange], complete: bool) -> String {
    if ranges.is_empty() && kind == CURRENT {
        let metadata = &source.coverage_limits["personal"];
        if let (Some(start), Some(end)) = (
            metadata["excerpt_start"].as_u64(),
            metadata["excerpt_end"].as_u64(),
        ) {
            return format!("摘录字符 [{start}, {end})");
        }
    }
    if complete {
        compact_ranges_label(ranges)
    } else {
        ranges_label(ranges)
    }
}

// Historical attachments can display every span or the coalesced view. Compare
// decoded Markdown with the published spelling before attributing a shared quote.
pub(crate) fn matches_published_ranges(ranges: &[SourceRange], displayed: &str) -> bool {
    displayed == inline_label(ranges_label(ranges)) || displayed == compact_ranges_label(ranges)
}

fn inline_label(label: String) -> String {
    if label.contains(['\r', '\n']) {
        label.replace(['\r', '\n'], " ")
    } else {
        label
    }
}

pub(crate) fn context_visible(refs: &[EvidenceRef]) -> impl Fn(&str) -> bool + '_ {
    let lines: BTreeSet<_> = refs
        .iter()
        .flat_map(|r| r.quote.lines().map(str::trim))
        .collect();
    move |text| !text.lines().all(|line| lines.contains(line.trim()))
}

fn merge_spans(spans: &mut Vec<(u64, u64)>) {
    spans.sort_unstable();
    spans.dedup_by(|next, prev| {
        if next.0 > prev.1 {
            return false;
        }
        prev.1 = prev.1.max(next.1);
        true
    });
}

fn merge_rows(prev: &mut SourceRange, next: &SourceRange, exact_columns: bool) -> bool {
    if next.unit != prev.unit
        || next.start > prev.end
        || prev.start > next.end
        || next.label != prev.label
    {
        return false;
    }
    if next.column_start != prev.column_start || next.column_end != prev.column_end {
        if exact_columns {
            return false;
        }
        if let (Some(cs), Some(ce)) = (next.column_start, next.column_end) {
            prev.column_start = Some(prev.column_start.map_or(cs, |old| old.min(cs)));
            prev.column_end = Some(prev.column_end.map_or(ce, |old| old.max(ce)));
        }
    }
    prev.start = prev.start.min(next.start);
    prev.end = prev.end.max(next.end);
    true
}

fn append_positions(out: &mut String, start: u64, end: u64) {
    write!(out, "{start}").unwrap();
    if end - start != 1 {
        write!(out, "–{}", end - 1).unwrap();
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

pub(super) fn compact_ranges_label(ranges: &[SourceRange]) -> String {
    if let Some((first, rest)) = ranges.split_first() {
        let mut span = first.clone();
        if rest.iter().all(|range| merge_rows(&mut span, range, true)) {
            return inline_label(range_label(&span));
        }
    }
    struct Group {
        span: SourceRange,
        columns: Vec<(u64, u64)>,
    }
    let mut position = group_index();
    let mut groups = Vec::<Group>::new();
    for range in ranges {
        let mut span = range.clone();
        let column = span.column_start.take().zip(span.column_end.take());
        span.label = span.label.map(inline_label);
        let key = (span.unit as u8, span.start, span.end, span.label.clone());
        if let Some(group) = groups.get_mut(position(key)) {
            group.columns.extend(column);
        } else {
            groups.push(Group {
                span,
                columns: column.into_iter().collect(),
            });
        }
    }
    for group in &mut groups {
        merge_spans(&mut group.columns);
    }
    groups.dedup_by(|next, prev| {
        next.columns == prev.columns && merge_rows(&mut prev.span, &next.span, true)
    });
    let mut text = String::new();
    for group in groups {
        append_range(&mut text, &group.span, group.columns);
    }
    text
}

pub(super) fn range_label(range: &SourceRange) -> String {
    ranges_label(std::slice::from_ref(range))
}

fn ranges_label(ranges: &[SourceRange]) -> String {
    let mut text = String::with_capacity(64);
    for range in ranges {
        append_range(&mut text, range, range.column_start.zip(range.column_end));
    }
    text
}

fn append_range(
    out: &mut String,
    range: &SourceRange,
    columns: impl IntoIterator<Item = (u64, u64)>,
) {
    if !out.is_empty() {
        out.push('、');
    }
    if let Some(label) = &range.label {
        write!(out, "{label} · ").unwrap();
    }
    // Stored ranges are half-open. Display page, row and column numbers inclusively.
    let unit = unit_label(range.unit);
    match range.unit {
        SourceRangeUnit::TextChar | SourceRangeUnit::Byte => {
            write!(out, "{unit} [{}, {})", range.start, range.end).unwrap();
        }
        _ => {
            out.push_str("第 ");
            append_positions(out, range.start, range.end);
            write!(out, " {unit}").unwrap();
        }
    }
    let mut columns = columns.into_iter();
    if let Some((start, end)) = columns.next() {
        out.push_str("，第 ");
        append_positions(out, start, end);
        for (start, end) in columns {
            out.push('、');
            append_positions(out, start, end);
        }
        out.push_str(" 列");
    }
}

fn omitted_ranges(source: &ReportSource, exact_columns: bool) -> Result<Vec<String>, ReportError> {
    let raw = &source.coverage_limits["evidence_audit"]["omitted_ranges"];
    let mut position = group_index();
    let mut groups: Vec<Vec<SourceRange>> = Vec::new();
    for value in raw.as_array().into_iter().flatten() {
        let range = SourceRange::deserialize(value).map_err(|_| invalid("未覆盖范围格式无效"))?;
        range
            .validate()
            .map_err(|_| invalid("未覆盖范围位置无效"))?;
        let key = (range.unit as u8, range.label.clone());
        if let Some(group) = groups.get_mut(position(key)) {
            group.push(range);
        } else {
            groups.push(vec![range]);
        }
    }
    let mut gaps = Vec::new();
    for mut list in groups {
        list.sort_by_key(|range| (range.start, range.end));
        list.dedup_by(|range, prev| merge_rows(prev, range, exact_columns));
        for range in list {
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
