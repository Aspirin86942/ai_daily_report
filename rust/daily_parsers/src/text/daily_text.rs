use super::common::{
    check_time, label_value, markdown_separator, matches_label, priority_marker, text_segments,
    LightTextError, LightTextWarning, Selection, TextOutcome,
};
use super::windows::RawExcerpt;
use crate::contract::{
    column_label, AuditTextBuilder, ContentUnitKind, SourceRange, SourceRangeUnit,
    MAX_CONTENT_UNITS, MAX_RANGES_PER_UNIT,
};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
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
    log: bool,
    ordinary: bool,
    deadline: Option<Instant>,
) -> Result<WindowPieces<'_>, LightTextError> {
    let bytes = log || ordinary && raw.truncated;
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
    let mut pages = input
        .splitn(if page_breaks { usize::MAX } else { 1 }, '\x0c')
        .peekable();
    let mut seen = HashMap::<(bool, &str), usize>::new();
    let mut output: Vec<Piece<'_>> = Vec::new();
    let mut contexts = Vec::new();
    let (mut previous_byte, mut previous_char) = (0, 0);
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
            header: (ordinary && (raw.text_byte_start == 0 || !contexts.is_empty()))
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
                // 一条记录需为首次出现留一个范围。满额后由当前页开始下一组。
                let previous = seen
                    .get(&key)
                    .copied()
                    .filter(|&i| output[i].repeats.len() < MAX_RANGES_PER_UNIT - 1);
                if let Some(i) = previous {
                    output[i].repeats.push(span);
                    continue;
                }
                seen.insert(key, output.len());
            }
            output.push(Piece {
                text,
                chars,
                page: contexts.len(),
                margin,
                unit,
                span,
                repeats: vec![],
            });
        }
        contexts.push(context);
    }
    let chars_read = (ordinary && !bytes)
        .then(|| previous_char + raw.text[previous_byte..].chars().count() as u64);
    Ok(WindowPieces {
        lines: output,
        pages: contexts,
        chars_read,
        bounded,
    })
}

struct Candidate {
    window: usize,
    prefix: Option<Rc<[usize]>>,
    rows: Range<usize>,
    kind: ContentUnitKind,
    heading: Option<usize>,
    level: usize,
    cost: u64, // includes one separator
    rank: u8,
}

impl Candidate {
    fn in_section(mut self, heading: Option<usize>, first: bool) -> Self {
        self.heading = heading;
        if first {
            self.rank = self.rank.min(3);
        }
        self
    }

    fn line(window: usize, index: usize, piece: &Piece<'_>) -> Self {
        Self {
            window,
            prefix: None,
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
    if priority_marker(text, true) {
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

fn unit_prefix_end(pieces: &[Piece<'_>], pages: &[PageContext<'_>], index: usize) -> usize {
    index
        + pieces[index..]
            .iter()
            .enumerate()
            .take_while(|(offset, p)| {
                p.page == pieces[index].page
                    && (p.text.is_empty()
                        || Some(index + offset) == pages[p.page].unit_header
                        || label_value(p.text, UNIT_LABELS).is_some())
            })
            .count()
}

struct TextTable {
    header: Range<usize>,
    units: Range<usize>,
    end: usize,
    prefix: Rc<[usize]>,
    prefix_chars: u64,
}

impl TextTable {
    fn continues_on(&self, parts: &WindowPieces<'_>, start: usize, header: &Range<usize>) -> bool {
        let lines = &parts.lines;
        let previous = lines[self.header.start].page;
        let current = lines[header.start].page;
        // 同名列可能出现在不同项目里。只有相邻页、页眉延续、表头一致且中间无正文才沿用单位。
        previous + 1 == current
            && parts.pages[current].continues(&parts.pages[previous])
            && self
                .header
                .clone()
                .map(|i| lines[i].text)
                .eq(header.clone().map(|i| lines[i].text))
            && lines[self.end..start]
                .iter()
                .all(|p| p.margin || p.text.is_empty())
    }

    fn at(
        parts: &WindowPieces<'_>,
        start: usize,
        columns: usize,
        previous: Option<&Self>,
    ) -> Option<Self> {
        let lines = &parts.lines;
        let page_number = lines[start].page;
        let (header, separator) = table_header(lines, columns, page_number)?;
        let page = &parts.pages[page_number];
        let mut units = start + usize::from(Some(start) == page.unit_header)..columns;
        let local_units = lines[units.clone()].iter().any(|p| !p.text.is_empty());
        let page_unit = page.unit_header.filter(|_| !local_units);
        if !local_units && page_unit.is_none() {
            if let Some(last) = previous.filter(|last| last.continues_on(parts, start, &header)) {
                units = last.units.clone();
            }
        }
        let end = header.end
            + lines[header.end..]
                .iter()
                .take_while(|p| p.page == page_number && !p.margin && p.text.contains(separator))
                .count();
        let prefix: Rc<[usize]> = page_unit
            .into_iter()
            .chain(units.clone())
            .chain(header.clone())
            .filter(|&i| !lines[i].text.is_empty())
            .take(MAX_RANGES_PER_UNIT)
            .collect();
        let prefix_chars = prefix.iter().map(|&i| lines[i].chars + 1).sum();
        Some(Self {
            header,
            units,
            end,
            prefix,
            prefix_chars,
        })
    }

    fn group(&self, pieces: &[Piece<'_>], window: usize, start: usize, budget: u64) -> Candidate {
        // 首行始终作为一个完整候选，最终是否选中由统一预算决定。其余行不能跨优先级。
        let rank = fact_rank(pieces[start].text);
        let mut cost = self.prefix_chars + pieces[start].chars + 1;
        let mut end = start + 1;
        while end < self.end {
            let next = cost + pieces[end].chars + 1;
            if next > budget.min(TABLE_GROUP_CHARS)
                || self.prefix.len() + end - start == MAX_RANGES_PER_UNIT
                || fact_rank(pieces[end].text) != rank
            {
                break;
            }
            cost = next;
            end += 1;
        }
        Candidate {
            window,
            prefix: Some(self.prefix.clone()),
            rows: start..end,
            kind: ContentUnitKind::TableRow,
            heading: None,
            level: 0,
            cost,
            rank,
        }
    }
}

fn candidates(
    all: &mut Vec<Candidate>,
    parts: &WindowPieces<'_>,
    window: usize,
    sampled: bool,
    budget: u64,
    deadline: Option<Instant>,
) -> Result<bool, LightTextError> {
    let pieces = &parts.lines;
    let pages = &parts.pages;
    let mut bounded = false;
    let mut section = None;
    let mut first = true;
    let mut index = 0;
    let mut units_end = 0;
    let mut leading_rows = sampled && window != 0;
    let mut previous_table = None;
    let last_line = pieces.iter().rposition(|p| !p.text.is_empty());
    while index < pieces.len() {
        check_time(deadline)?;
        let text = pieces[index].text;
        if text.trim().is_empty() {
            index += 1;
            continue;
        }
        if index >= units_end {
            units_end = unit_prefix_end(pieces, pages, index);
        }
        if let Some(table) = TextTable::at(parts, index, units_end, previous_table.as_ref()) {
            leading_rows = false;
            let mut row = table.header.end;
            if row < table.end
                && table.prefix_chars < budget
                && table.prefix.len() < MAX_RANGES_PER_UNIT
            {
                while row < table.end {
                    check_time(deadline)?;
                    let group = table.group(pieces, window, row, budget);
                    row = group.rows.end;
                    all.push(group.in_section(section, first));
                    first = false;
                }
                index = table.end;
                previous_table = Some(table);
                continue;
            }
            if row < table.end || sampled {
                bounded = true;
                index = table.end;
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
        let rank = if level == 0 && pieces[index].chars < budget {
            fact_rank(text)
        } else {
            4
        };
        all.push(
            Candidate {
                kind,
                level,
                rank,
                ..Candidate::line(window, index, &pieces[index])
            }
            .in_section(section, first),
        );
        first = kind == ContentUnitKind::Heading;
        if first {
            section = Some(all.len() - 1);
        }
        index += 1;
    }
    Ok(bounded)
}

fn candidate_order(all: &mut [Candidate], parts: &[Vec<Piece<'_>>], log: bool) -> Vec<usize> {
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
        for i in first.into_iter().chain(last) {
            all[i].rank = 0;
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
    order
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
        let parsed = pieces(window, log, !log && warning.is_none(), deadline)?;
        bounded |= parsed.bounded;
        if let Some(end) = parsed.chars_read.filter(|&n| n > 0) {
            // A decoded extent lets later budgets take the complement of exact
            // character ranges without reopening the file or guessing UTF-8 widths.
            builder.read(SourceRange::new(SourceRangeUnit::TextChar, 0, end, None));
        }
        if log {
            for (i, p) in parsed
                .lines
                .iter()
                .enumerate()
                .filter(|(_, p)| !p.text.is_empty())
            {
                all.push(Candidate::line(w, i, p));
            }
        } else {
            bounded |= candidates(&mut all, &parsed, w, sampled, budget, deadline)?;
        }
        parts.push(parsed.lines);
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
        for i in candidate_order(&mut all, &parts, log) {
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
        if let Some(prefix) = c.prefix {
            let lines = prefix.iter().copied().chain(c.rows).map(|i| &pieces[i]);
            let text = lines.clone().map(|p| p.text).collect::<Vec<_>>().join("\n");
            kept[i] = builder.push_exact(&text, c.kind, lines.flat_map(Piece::ranges).collect());
        } else {
            let p = &pieces[c.rows.start];
            kept[i] = builder.push_exact(p.text, c.kind, p.ranges().collect());
        }
    }
    let (text, audit, truncated) = builder.finish_with_omissions(bounded);
    Ok((text, truncated, warning, audit))
}
