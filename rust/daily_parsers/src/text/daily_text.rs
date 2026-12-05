use super::{
    check_time, column_label, is_attention_fact, markdown_separator, matches_label, text_segments,
    LightTextError, LightTextWarning, RawExcerpt, Selection, TextOutcome,
};
use crate::contract::{
    AuditTextBuilder, ContentUnitKind, SourceRange, SourceRangeUnit, MAX_CONTENT_UNITS,
    MAX_RANGES_PER_UNIT,
};
use std::collections::HashMap;
use std::ops::Range;
use std::time::Instant;

const MAX_PIECES: usize = 16_384;
const TABLE_GROUP_CHARS: u64 = 512;

struct Piece<'a> {
    text: &'a str,
    chars: u64,
    page: usize,
    margin: bool,
    unit: SourceRangeUnit,
    span: Range<u64>,
    // Only repeated, explicitly labelled page furniture has additional locations.
    repeats: Vec<Range<u64>>,
}

impl Piece<'_> {
    fn ranges(&self) -> impl Iterator<Item = SourceRange> + '_ {
        std::iter::once(&self.span)
            .chain(&self.repeats)
            .map(|s| SourceRange::new(self.unit, s.start, s.end, None))
    }
}

const UNIT_LABELS: &[&str] = &["单位", "金额单位", "数量单位", "unit", "units"];

pub(super) fn label_value<'a>(text: &'a str, labels: &[&str]) -> Option<&'a str> {
    let (key, value) = text.split_once([':', '：'])?;
    matches_label(key.trim(), labels).then(|| value.trim())
}

fn declares_units(value: &str) -> bool {
    value
        .split(['(', '（', '[', '【', '|', '，', ',', '；', ';'])
        .any(|field| {
            field.split_once([':', '：']).is_some_and(|(key, value)| {
                !value.trim_matches([' ', '）', ')', '】', ']']).is_empty()
                    && key
                        .split_whitespace()
                        .next_back()
                        .is_some_and(|key| matches_label(key, UNIT_LABELS))
            })
        })
}

struct PageContext<'a> {
    header: Option<&'a str>,
    footer: Option<&'a str>,
    unit_header: Option<usize>,
}

impl PageContext<'_> {
    fn continues(&self, previous: &Self) -> bool {
        self.header
            .filter(|h| !h.is_empty())
            .is_some_and(|current| previous.header.or(previous.footer) == Some(current))
    }
}

struct WindowPieces<'a> {
    lines: Vec<Piece<'a>>,
    pages: Vec<PageContext<'a>>,
    chars_read: Option<u64>,
    bounded: bool,
}

fn pieces(
    raw: &RawExcerpt,
    bytes: bool,
    ordinary: bool,
    log: bool,
    deadline: Option<Instant>,
) -> Result<WindowPieces<'_>, LightTextError> {
    let eof = !raw.truncated || raw.source == "tail";
    let skip = if log {
        raw.text
            .strip_suffix('\n')
            .unwrap_or(&raw.text)
            .rmatch_indices('\n')
            .nth(MAX_PIECES - 1)
            .map_or(0, |(index, _)| index + 1)
    } else {
        0
    };
    let input = &raw.text[skip..];
    let page_breaks = ordinary && input.contains('\x0c');
    let mut pages = input.split(|c| page_breaks && c == '\x0c').peekable();
    let mut seen = HashMap::<(bool, &str), usize>::new();
    let mut output: Vec<Piece<'_>> = Vec::new();
    let mut contexts = Vec::new();
    let (mut previous_byte, mut previous_char) = (0, 0);
    let mut page_start = raw.text_byte_start == 0;
    let mut page_number = 0;
    let mut bounded = skip != 0;
    while let Some(page) = pages.next() {
        check_time(deadline)?;
        if contexts.len() >= MAX_PIECES || output.len() >= MAX_PIECES {
            bounded = true;
            break;
        }
        let complete_end = pages.peek().is_some() || eof;
        let page_body = page.trim();
        let first = page_body.lines().next().unwrap_or("").trim();
        let last = page_body.lines().next_back().unwrap_or("").trim();
        let mut context = PageContext {
            header: (ordinary && page_start)
                .then(|| label_value(first, &["页眉", "header"]))
                .flatten(),
            footer: (ordinary && complete_end)
                .then(|| label_value(last, &["页脚", "footer"]))
                .flatten(),
            unit_header: None,
        };
        for part in text_segments(page, complete_end) {
            if output.len() >= MAX_PIECES {
                bounded = true;
                break;
            }
            check_time(deadline)?;
            // Tabs delimit fields even when either field is empty.
            let text = if ordinary && part.contains('\t') {
                part.trim_end_matches(['\r', '\n'])
            } else {
                part.trim()
            };
            if text.is_empty() && output.last().is_none_or(|p| p.text.is_empty()) {
                continue;
            }
            let start = text.as_ptr() as usize - raw.text.as_ptr() as usize;
            let end = start + text.len();
            let chars = text.chars().count() as u64;
            let (unit, span) = if bytes {
                let base = raw.text_byte_start;
                (
                    SourceRangeUnit::Byte,
                    base + start as u64..base + end as u64,
                )
            } else {
                previous_char += raw.text[previous_byte..start].chars().count() as u64;
                let span = previous_char..previous_char + chars;
                previous_byte = end;
                previous_char = span.end;
                (SourceRangeUnit::TextChar, span)
            };
            let trimmed = text.trim();
            let header = context.header.is_some() && std::ptr::eq(trimmed, first);
            let footer = context.footer.is_some() && std::ptr::eq(trimmed, last);
            let margin = header || footer;
            if header && context.header.is_some_and(declares_units) {
                // Each table needs the actual unit declaration for its own page.
                context.unit_header = Some(output.len());
            } else if page_breaks && margin {
                let key = (header, text);
                if let Some(previous) = seen.get(&key).map(|&i| &mut output[i]) {
                    if previous.repeats.len() < MAX_RANGES_PER_UNIT - 1 {
                        previous.repeats.push(span);
                        continue;
                    }
                }
                seen.insert(key, output.len());
            }
            output.push(Piece {
                text,
                chars,
                page: page_number,
                margin,
                unit,
                span,
                repeats: vec![],
            });
        }
        contexts.push(context);
        page_start = true;
        page_number += 1;
    }
    let chars_read =
        (!bytes).then(|| previous_char + raw.text[previous_byte..].chars().count() as u64);
    Ok(WindowPieces {
        lines: output,
        pages: contexts,
        chars_read,
        bounded,
    })
}

struct Candidate {
    window: usize,
    page_unit: Option<usize>,
    units: Range<usize>,
    header: Range<usize>,
    rows: Range<usize>,
    kind: ContentUnitKind,
    heading: Option<usize>,
    level: usize,
    cost: u64, // includes one separator
    rank: u8,
}

impl Candidate {
    fn line(window: usize, index: usize, piece: &Piece<'_>) -> Self {
        Self {
            window,
            page_unit: None,
            units: 0..0,
            header: 0..0,
            rows: index..index + 1,
            kind: ContentUnitKind::Text,
            heading: None,
            level: 0,
            cost: piece.chars + 1,
            rank: 0,
        }
    }
}

fn heading_level(text: &str) -> usize {
    let hashes = text.bytes().take_while(|&b| b == b'#').count();
    if hashes != 0 {
        return hashes.min(6);
    }
    let ordinal = text
        .strip_prefix('第')
        .and_then(|s| s.split_once(['章', '节']));
    let numbered = ordinal.is_some_and(|(n, title)| {
        !n.is_empty()
            && !title.trim().is_empty()
            && n.chars()
                .all(|c| c.is_ascii_digit() || "一二三四五六七八九十百零〇".contains(c))
            && !title.contains(['。', '！', '？', '；', '，'])
    });
    usize::from(
        numbered
            || matches!(
                text.trim_end_matches([':', '：']),
                "结论" | "结语" | "审批条件" | "最终结论"
            )
            || (text.starts_with('【') && text.ends_with('】')),
    )
}

fn fact_rank(text: &str) -> u8 {
    if is_attention_fact(text)
        || [
            "结论",
            "综上",
            "仅当",
            "除非",
            "不得",
            "不能",
            "未经",
            "例外",
            "除外",
            "仅限",
            "如果",
            "否则",
            "未通过",
            "尚未",
            "不代表",
            "conclusion",
            "unless",
            "only if",
            "must not",
        ]
        .iter()
        .any(|s| text.contains(s))
    {
        1
    } else {
        4
    }
}

fn table_header(pieces: &[Piece<'_>], at: usize, page: usize) -> Option<(Range<usize>, char)> {
    let line = pieces.get(at).filter(|p| p.page == page && !p.margin)?.text;
    let next = pieces
        .get(at + 1)
        .filter(|p| p.page == page && !p.margin)?
        .text;
    if line.contains('|') && markdown_separator(next) {
        return Some((at..at + 2, '|'));
    }
    // Plain text can have explicitly named tabular columns. A data row in a
    // sampled window cannot establish its own header just by containing tabs.
    if line.contains('\t')
        && next.contains('\t')
        && line.split('\t').any(|cell| {
            matches_label(
                column_label(cell),
                &[
                    "项目", "名称", "指标", "数量", "金额", "单位", "item", "quantity", "amount",
                    "unit",
                ],
            )
        })
    {
        return Some((at..at + 1, '\t'));
    }
    None
}

fn candidates(
    all: &mut Vec<Candidate>,
    pieces: &[Piece<'_>],
    pages: &[PageContext<'_>],
    window: usize,
    sampled: bool,
    budget: u64,
    deadline: Option<Instant>,
) -> Result<bool, LightTextError> {
    let mut bounded = false;
    let mut section = None;
    let mut first = true;
    let mut index = 0;
    let mut units_end = 0;
    let mut leading_rows = sampled && window != 0;
    let mut previous_table: Option<(Range<usize>, Range<usize>, usize)> = None;
    let last_line = pieces.iter().rposition(|p| !p.text.is_empty());
    while index < pieces.len() {
        check_time(deadline)?;
        let text = pieces[index].text;
        if text.trim().is_empty() {
            index += 1;
            continue;
        }
        if index >= units_end {
            units_end = index
                + pieces[index..]
                    .iter()
                    .enumerate()
                    .take_while(|(offset, p)| {
                        p.page == pieces[index].page
                            && (p.text.is_empty()
                                || Some(index + offset) == pages[p.page].unit_header
                                || label_value(p.text, UNIT_LABELS).is_some())
                    })
                    .count();
        }
        let columns = units_end;
        if let Some((header, separator)) = table_header(pieces, columns, pieces[index].page) {
            leading_rows = false;
            let page = &pages[pieces[columns].page];
            let mut units = index + usize::from(Some(index) == page.unit_header)..columns;
            let local_units = pieces[units.clone()].iter().any(|p| !p.text.is_empty());
            let page_unit = page.unit_header.filter(|_| !local_units);
            if !local_units && page_unit.is_none() {
                // Repeated columns alone cannot establish that two projects
                // measure amounts in the same units across a page break.
                if let Some((previous, prev_units, prev_end)) = &previous_table {
                    if pieces[previous.start].page + 1 == pieces[columns].page
                        && page.continues(&pages[pieces[previous.start].page])
                        && previous
                            .clone()
                            .map(|i| pieces[i].text)
                            .eq(header.clone().map(|i| pieces[i].text))
                        && pieces[*prev_end..index]
                            .iter()
                            .all(|p| p.margin || p.text.is_empty())
                    {
                        units = prev_units.clone();
                    }
                }
            }
            let mut row = header.end;
            let end = row
                + pieces[row..]
                    .iter()
                    .take_while(|p| {
                        p.page == pieces[columns].page && !p.margin && p.text.contains(separator)
                    })
                    .count();
            let prefix_rows = page_unit
                .into_iter()
                .chain(units.clone())
                .chain(header.clone())
                .filter(|&i| !pieces[i].text.is_empty());
            let prefix: u64 = prefix_rows.clone().map(|i| pieces[i].chars + 1).sum();
            let prefix_lines = prefix_rows.count();
            if row < end && prefix < budget && prefix_lines < MAX_RANGES_PER_UNIT {
                while row < end {
                    check_time(deadline)?;
                    let start = row;
                    let rank = fact_rank(pieces[row].text);
                    let mut cost = prefix;
                    while row < end {
                        let next = cost + pieces[row].chars + 1;
                        if row > start
                            && (next > budget.min(TABLE_GROUP_CHARS)
                                || prefix_lines + row - start == MAX_RANGES_PER_UNIT
                                || fact_rank(pieces[row].text) != rank)
                        {
                            break;
                        }
                        cost = next;
                        row += 1;
                    }
                    all.push(Candidate {
                        window,
                        page_unit,
                        units: units.clone(),
                        header: header.clone(),
                        rows: start..row,
                        kind: ContentUnitKind::TableRow,
                        heading: section,
                        level: 0,
                        cost,
                        rank: if first { rank.min(3) } else { rank },
                    });
                    first = false;
                }
                previous_table = Some((header, units, end));
                index = end;
                continue;
            } else if row < end || sampled {
                bounded = true;
                index = end;
                continue;
            }
        }
        if (sampled && text.starts_with('|') && text.ends_with('|'))
            || (leading_rows && text.contains(['|', '\t']))
        {
            // The column header can be in an unread region.
            bounded = true;
            index += 1;
            continue;
        }
        leading_rows = false;
        let level = if Some(index) == last_line && !text.starts_with('#') {
            0
        } else {
            heading_level(text)
        };
        let kind = if level > 0 {
            ContentUnitKind::Heading
        } else {
            ContentUnitKind::Text
        };
        if level > 0 {
            while let Some(i) = section {
                if all[i].level < level {
                    break;
                }
                section = all[i].heading;
            }
        }
        let rank = fact_rank(text);
        all.push(Candidate {
            kind,
            heading: section,
            level,
            rank: if first { rank.min(3) } else { rank },
            ..Candidate::line(window, index, &pieces[index])
        });
        first = kind == ContentUnitKind::Heading;
        if first {
            section = Some(all.len() - 1);
        }
        index += 1;
    }
    Ok(bounded)
}

pub(super) fn audited_text(
    windows: &[RawExcerpt],
    max_chars: u64,
    log: bool,
    warning: Option<LightTextWarning>,
    deadline: Option<Instant>,
) -> Result<TextOutcome, LightTextError> {
    let sampled = windows.len() > 1;
    let raw = &windows[0];
    let mut builder = AuditTextBuilder::new(max_chars, "text");
    builder.set_encoding(raw.encoding);
    let mut all = Vec::new();
    let mut parts = Vec::new();
    let mut bounded = raw.truncated;
    let budget = max_chars + 1;
    for (w, window) in windows.iter().enumerate() {
        if let Some(range) = window.byte_range() {
            builder.read(range);
        }
        let ordinary = !log && warning.is_none();
        let WindowPieces {
            lines: pieces,
            pages,
            chars_read,
            bounded: limited,
        } = pieces(
            window,
            log || ordinary && raw.truncated,
            ordinary,
            log,
            deadline,
        )?;
        bounded |= limited;
        if let Some(end) = chars_read.filter(|&n| n > 0 && warning.is_none()) {
            // A decoded extent lets later budgets take the complement of exact
            // character ranges without reopening the file or guessing UTF-8 widths.
            builder.read(SourceRange::new(SourceRangeUnit::TextChar, 0, end, None));
        }
        if log {
            for (i, p) in pieces
                .iter()
                .enumerate()
                .filter(|(_, p)| !p.text.is_empty())
            {
                all.push(Candidate::line(w, i, p));
            }
        } else {
            bounded |= candidates(&mut all, &pieces, &pages, w, sampled, budget, deadline)?;
        }
        parts.push(pieces);
    }
    let title = if log {
        "Log tail preview"
    } else {
        "Text preview"
    };
    let source = if sampled {
        "head_middle_tail"
    } else {
        raw.source
    };
    let mut metadata = format!(
        "{title}\nexcerpt_source: {source}\nread_window_truncated: {}",
        raw.truncated
    );
    if let Some(warning) = warning {
        metadata.push_str(&format!("\nwarning: {}", warning.code()));
    }
    let meta_cost = metadata.chars().count() as u64 + 1;
    let reserve_meta = log && meta_cost <= budget;
    let remaining = budget - if reserve_meta { meta_cost } else { 0 };
    let mut selection = Selection::new(
        all.len(),
        remaining,
        MAX_CONTENT_UNITS - usize::from(reserve_meta),
    );
    if !selection.keep(0..all.len(), |i| all[i].cost) {
        bounded = true;
        let mut order: Vec<_> = (0..all.len())
            .filter(|&i| all[i].kind != ContentUnitKind::Heading)
            .collect();
        if log {
            order.reverse();
        } else {
            let mut body = order
                .iter()
                .copied()
                .filter(|&i| !parts[all[i].window][all[i].rows.start].margin);
            let first = body.next();
            let last = body.next_back().or(first);
            if let Some(first) = first {
                all[first].rank = 0;
            }
            if let Some(last) = last {
                all[last].rank = 0;
            }
            // Give a representative headed section near the middle an opportunity
            // even when an early section has a long run of ordinary facts.
            if let Some(&i) = order
                .iter()
                .filter(|&&i| all[i].heading.is_some_and(|h| h + 1 == i))
                .min_by_key(|&&i| i.abs_diff(all.len() / 2))
            {
                all[i].rank = 0;
            }
            order.sort_by_key(|&i| (all[i].rank, Some(i) != last));
        }
        for i in order {
            check_time(deadline)?;
            let required = std::iter::successors(Some(i), |&i| all[i].heading);
            selection.keep(required, |i| all[i].cost);
        }
    }
    if reserve_meta || (meta_cost <= selection.remaining && selection.slots > 0) {
        builder.push_exact(&metadata, ContentUnitKind::Heading, vec![]);
    } else {
        bounded = true;
    }
    let kept = &mut selection.kept;
    for (i, c) in all.into_iter().enumerate() {
        if !kept[i] || c.heading.is_some_and(|h| !kept[h]) {
            kept[i] = false;
            continue;
        }
        let pieces = &parts[c.window];
        if c.header.is_empty() {
            let p = &pieces[c.rows.start];
            kept[i] = builder.push_exact(p.text, c.kind, p.ranges().collect());
        } else {
            let lines = c
                .page_unit
                .into_iter()
                .chain(c.units)
                .chain(c.header)
                .chain(c.rows)
                .map(|i| &pieces[i])
                .filter(|p| !p.text.is_empty());
            let text = lines.clone().map(|p| p.text).collect::<Vec<_>>().join("\n");
            kept[i] = builder.push_exact(&text, c.kind, lines.flat_map(Piece::ranges).collect());
        }
    }
    let (text, audit, truncated) = builder.finish();
    Ok((text, bounded || truncated, warning, audit))
}
