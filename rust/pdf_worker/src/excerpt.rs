use crate::error::PdfError;
use std::collections::{BTreeMap, BinaryHeap};

mod layout;
pub(crate) mod text;
pub(super) use layout::{format_page_text, page_bounds, read_page_text};
use text::{is_valid_text_char, lines};

use daily_parsers::contract::{
    AuditTextBuilder, ContentUnitKind, SourceRange, SourceRangeUnit, MAX_CONTENT_UNITS,
};

#[derive(Clone, Copy)]
struct Budget {
    chars: usize,
    lines: usize,
}

impl Budget {
    fn share(self, pages: usize) -> Self {
        Self {
            chars: self.chars.div_ceil(pages),
            lines: self.lines.div_ceil(pages),
        }
    }

    fn take(&mut self, cost: usize) -> bool {
        if self.lines == 0 || cost > self.chars {
            return false;
        }
        self.lines -= 1;
        self.chars -= cost;
        true
    }
}

struct Candidate {
    index: usize,
    cost: usize,
    text: String,
    selected: bool,
}

impl Candidate {
    fn new(index: usize, cost: usize, text: &str) -> Self {
        Self {
            index,
            cost,
            text: text.to_owned(),
            selected: false,
        }
    }
}

#[derive(Default)]
struct Page {
    number: u64,
    lines_total: usize,
    shortest: Option<Candidate>,
    candidates: Vec<Candidate>,
    selected: usize,
}

/// Write selected native lines with their page evidence, returning whether selection omitted text.
pub(super) fn extract(
    total: u64,
    numbers: &[u64],
    max_chars: usize,
    builder: &mut AuditTextBuilder,
    mut load: impl FnMut(u64) -> Result<String, PdfError>,
) -> Result<bool, PdfError> {
    // A newline is charged to every line, with one free leading newline for the document.
    let limit = Budget {
        chars: max_chars.saturating_add(1),
        lines: MAX_CONTENT_UNITS,
    };
    let share = limit.share(numbers.len());
    let mut overflow = Overflow {
        lines: BTreeMap::new(),
        free: limit,
    };
    let mut reservations = BinaryHeap::new();
    let mut reserved_chars = 0usize;
    let mut preview = None;
    let mut pages = Vec::with_capacity(numbers.len());

    for &number in numbers {
        let text = load(number)?;
        let mut page = Page {
            number,
            ..Page::default()
        };
        let mut local = share;
        let mut extra_index = 0;
        let mut shortest: Option<(usize, usize, &str)> = None;
        for (index, line) in lines(&text).enumerate() {
            let cost = line.chars().count() + 1;
            page.lines_total += 1;
            if cost <= limit.chars && shortest.is_none_or(|(_, old, _)| cost < old) {
                shortest = Some((index, cost, line));
            }
            if local.take(cost) {
                page.candidates.push(Candidate::new(index, cost, line));
            } else if cost <= limit.chars {
                // Earlier overflow lines on another page outrank a long cover's later lines.
                // This retains refill candidates even when the remaining pages turn out blank.
                let rank = (extra_index, pages.len());
                extra_index += 1;
                overflow.retain(rank, index, cost, line);
            }
            if index == 0 && cost > limit.chars && reservations.is_empty() && preview.is_none() {
                preview = safe_preview(line, max_chars).map(|value| (number, value.to_owned()));
            }
        }

        if let Some((index, cost, line)) = shortest {
            let page_index = pages.len();
            page.shortest = Some(Candidate::new(index, cost, line));
            reservations.push((cost, page_index));
            reserved_chars += cost;
        }
        pages.push(page);
        // Hold at most one output budget of page minima, even for 10,000 large pages.
        // For equal costs the earlier requested page keeps its reservation.
        while reserved_chars > limit.chars || reservations.len() > limit.lines {
            let (cost, index) = reservations.pop().expect("over budget with a reservation");
            reserved_chars -= cost;
            pages[index].shortest = None;
        }
    }

    for ((_, page), line) in overflow.lines {
        pages[page].candidates.push(line);
    }
    let mut spare = Budget {
        chars: limit.chars - reserved_chars,
        lines: limit.lines - reservations.len(),
    };
    for page in &mut pages {
        page.select_first(share, &mut spare);
    }

    let mut claimants = pages.iter().filter(|p| p.needs_refill()).count();
    for page in pages.iter_mut().filter(|p| p.needs_refill()) {
        let before = spare.share(claimants);
        claimants -= 1;
        let mut allowance = before;
        page.fill(&mut allowance);
        spare.chars -= before.chars - allowance.chars;
        spare.lines -= before.lines - allowance.lines;
    }
    // Reclaim unused shares from the already retained candidates, in requested page order.
    let mut truncated = pages.len() < total as usize;
    let mut preview = preview.filter(|_| reservations.is_empty());
    for mut page in pages {
        if page.selected > 0 {
            page.fill(&mut spare);
        }
        truncated |= page.selected < page.lines_total;
        let fallback = preview
            .take_if(|(number, _)| *number == page.number)
            .map(|(_, text)| text);
        page.write(builder, fallback);
    }
    Ok(truncated)
}

struct Overflow {
    lines: BTreeMap<(usize, usize), Candidate>,
    free: Budget,
}

impl Overflow {
    fn retain(&mut self, rank: (usize, usize), index: usize, cost: usize, line: &str) {
        // Only evict lower-priority lines when the replacement fits both limits.
        let mut available = self.free;
        if !available.take(cost) {
            let mut lower = self.lines.range(rank..).rev();
            let mut evictions = 0;
            loop {
                let Some((_, candidate)) = lower.next() else {
                    return;
                };
                available.chars += candidate.cost;
                available.lines += 1;
                evictions += 1;
                if available.take(cost) {
                    break;
                }
            }
            for _ in 0..evictions {
                self.lines.pop_last();
            }
        }
        self.free = available;
        self.lines.insert(rank, Candidate::new(index, cost, line));
    }
}

impl Page {
    fn write(self, builder: &mut AuditTextBuilder, preview: Option<String>) {
        // Blank and omitted pages still belong to the read audit, even without a content unit.
        let range = SourceRange::new(SourceRangeUnit::PdfPage, self.number, self.number + 1, None);
        builder.read(range.clone());
        let selected = self
            .candidates
            .into_iter()
            .filter(|line| line.selected)
            .map(|line| line.text);
        for line in selected.chain(preview) {
            builder.push(&line, ContentUnitKind::Text, vec![range.clone()]);
        }
    }

    fn select_first(&mut self, share: Budget, spare: &mut Budget) {
        let Some(minimum) = self.shortest.take() else {
            return;
        };
        self.candidates.sort_unstable_by_key(|line| line.index);
        let cost = minimum.cost;
        let position = match self
            .candidates
            .binary_search_by_key(&minimum.index, |line| line.index)
        {
            Ok(position) => position,
            Err(position) => {
                self.candidates.insert(position, minimum);
                position
            }
        };
        // The minimum has already been charged. An earlier line only pays the difference.
        let preferred = self
            .candidates
            .iter()
            .position(|line| line.cost <= share.chars && line.cost - cost <= spare.chars)
            .unwrap_or(position);
        spare.chars -= self.candidates[preferred].cost - cost;
        self.candidates[preferred].selected = true;
        self.selected = 1;
    }

    fn needs_refill(&self) -> bool {
        self.selected > 0 && self.candidates.len() > 1
    }

    fn fill(&mut self, budget: &mut Budget) {
        for line in &mut self.candidates {
            if budget.lines == 0 || budget.chars <= 1 {
                break;
            }
            if !line.selected && budget.take(line.cost) {
                line.selected = true;
                self.selected += 1;
            }
        }
    }
}

// A partial numeric clause can lose a decimal, multiplier, unit or condition.
// Only emit a numeric claim at a complete sentence boundary (or as a whole line).
fn safe_preview(line: &str, max_chars: usize) -> Option<&str> {
    let cut = line
        .char_indices()
        .nth(max_chars)
        .map_or(line.len(), |(byte, _)| byte);
    if cut == line.len() {
        return Some(line);
    }
    // Keep a table row and its value together.
    if line.contains('\t') {
        return None;
    }
    let prefix = &line[..cut];
    let first_letter = prefix.find(char::is_alphabetic).unwrap_or(cut);
    let sentence_end = prefix
        .char_indices()
        .filter_map(|(i, c)| {
            let end = i + c.len_utf8();
            let complete = match c {
                '。' | '！' | '？' | '；' | ';' => true,
                '!' | '?' => line[end..].starts_with(char::is_whitespace),
                '.' if i > first_letter && line[end..].starts_with(char::is_whitespace) => {
                    // Avoid dotted abbreviations, numbered list prefixes and decimal separators.
                    line[..i]
                        .split_whitespace()
                        .next_back()
                        .is_some_and(|word| {
                            if word.chars().any(char::is_numeric) {
                                prefix
                                    .get(..i - word.len())
                                    .is_some_and(|before| first_letter < before.len())
                                    && line[end..]
                                        .split_whitespace()
                                        .next()
                                        .filter(|next| next.starts_with(char::is_uppercase))
                                        .is_some_and(|next| next.chars().any(char::is_lowercase))
                            } else {
                                word.chars().last().is_some_and(char::is_alphabetic)
                                    && word.chars().count() > 3
                                    && !word.contains('.')
                            }
                        })
                }
                _ => false,
            };
            complete.then_some(end)
        })
        .next_back();
    if let Some(end) = sentence_end {
        return Some(&line[..end]);
    }

    let mut pos = 0;
    let mut complete = 0;
    for part in line.split_inclusive(char::is_whitespace) {
        let word = part.trim_end();
        let quantitative = word.chars().any(|c| {
            c.is_numeric()
                || "零〇一二两三四五六七八九十百千万亿壹贰叁肆伍陆柒捌玖拾佰仟".contains(c)
        });
        if quantitative
            || (!word.is_empty() && !word.chars().any(char::is_alphabetic))
            || matches!(
                word,
                "USD" | "CNY" | "RMB" | "EUR" | "GBP" | "JPY" | "HKD" | "人民币"
            )
        {
            break;
        }
        if pos + word.len() > cut {
            if complete == 0 && word.starts_with(char::is_alphabetic) {
                return Some(prefix.trim_end()).filter(|s| s.chars().any(is_valid_text_char));
            }
            break;
        }
        if !word.is_empty() {
            complete = pos + word.len();
        }
        pos += part.len();
    }
    (complete > 0).then(|| &line[..complete])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn excerpt(
        total: u64,
        numbers: &[u64],
        max_chars: usize,
        load: impl FnMut(u64) -> Result<String, PdfError>,
    ) -> (String, Vec<u64>, bool) {
        let mut builder = AuditTextBuilder::new(max_chars as u64, "pdf");
        let partial = extract(total, numbers, max_chars, &mut builder, load).unwrap();
        let (content, audit, truncated) = builder.finish();
        assert!(
            !truncated,
            "selected lines must fit the audit budget in these fixtures"
        );
        let sources = audit
            .content_units
            .unwrap()
            .into_iter()
            .map(|unit| unit.ranges[0].start)
            .collect();
        (content, sources, partial)
    }

    #[test]
    fn complete_lines_around_a_blank_page_fit_without_truncation() {
        let (text, sources, partial) = excerpt(3, &[3, 2, 1], 5, |number| {
            Ok(match number {
                3 => "甲\r\n乙",
                2 => "\r\n\t",
                _ => "丙",
            }
            .to_owned())
        });
        assert_eq!(text, "甲\n乙\n丙");
        assert_eq!(sources, [3, 3, 1]);
        assert!(!partial);
    }

    #[test]
    fn failed_page_load_cannot_publish_partial_text_or_reads() {
        let mut builder = AuditTextBuilder::new(32, "pdf");
        let result = extract(2, &[1, 2], 32, &mut builder, |number| {
            if number == 1 {
                Ok("first page".into())
            } else {
                Err(PdfError::Pages)
            }
        });
        assert!(matches!(result, Err(PdfError::Pages)));
        let (text, audit, truncated) = builder.finish();
        assert!(text.is_empty() && !truncated);
        assert!(audit.read_ranges.unwrap().is_empty());
        assert!(audit.content_units.unwrap().is_empty());
    }

    #[test]
    fn preview_preserves_the_first_safe_line_source_and_marks_omissions() {
        let (text, sources, partial) = excerpt(3, &[3, 1, 2], 3, |number| {
            Ok(match number {
                3 => "123456.7kg",
                1 => "甲乙。金额123元",
                _ => "丙丁。已验收",
            }
            .to_owned())
        });
        assert_eq!(text, "甲乙。");
        assert_eq!(sources, [1]);
        assert!(partial);
    }

    #[test]
    fn failed_replacement_spends_nothing_and_keeps_lower_priority_lines() {
        let mut overflow = Overflow {
            lines: BTreeMap::new(),
            free: Budget { chars: 6, lines: 2 },
        };
        overflow.retain((0, 0), 0, 4, "abc");
        overflow.retain((1, 0), 1, 2, "d");
        overflow.retain((0, 1), 0, 3, "ef");
        assert_eq!((overflow.free.chars, overflow.free.lines), (0, 0));
        assert_eq!(overflow.lines.len(), 2);
        assert_eq!(overflow.lines[&(0, 0)].text, "abc");
        assert_eq!(overflow.lines[&(1, 0)].text, "d");
    }

    #[test]
    fn minima_favor_cheaper_lines_then_request_order_and_suppress_preview() {
        for (last, expected, source) in [("CC", "AA\nBB", 2), ("丙", "AA\n丙", 4)] {
            let (text, sources, partial) = excerpt(6, &[6, 2, 4], 5, |number| {
                Ok(match number {
                    6 => "长标题文字不能全部容纳\nAA",
                    2 => "BB",
                    _ => last,
                }
                .to_owned())
            });
            assert_eq!(text, expected);
            assert_eq!(sources, [6, source]);
            assert!(partial);
        }
    }

    #[test]
    fn refill_keeps_early_overflow_on_later_pages_and_reclaims_blank_shares() {
        let (text, sources, partial) = excerpt(3, &[3, 1, 2], 17, |number| {
            Ok(match number {
                3 => "a\n1\n2\n3\n4\n5\n6\n7\n8\n9\nx\ny\nz\nw\nu\nv",
                1 => "b\n2222\n3333",
                _ => "",
            }
            .to_owned())
        });
        assert_eq!(text, "a\n1\n2\n3\n4\nb\n2222");
        assert_eq!(sources, [3, 3, 3, 3, 3, 1, 1]);
        assert!(partial);
    }

    #[test]
    fn line_limit_still_applies_when_all_text_fits_the_character_budget() {
        let (text, sources, partial) = excerpt(3, &[3, 2, 1], usize::MAX, |number| {
            Ok(if number == 2 {
                String::new()
            } else {
                "甲\n".repeat(MAX_CONTENT_UNITS)
            })
        });
        assert!(partial);
        assert_eq!(text.lines().count(), MAX_CONTENT_UNITS);
        let (first, last) = sources.split_at(MAX_CONTENT_UNITS.div_ceil(2));
        assert!(first.iter().all(|&page| page == 3));
        assert_eq!(last.len(), MAX_CONTENT_UNITS / 2);
        assert!(last.iter().all(|&page| page == 1));
    }

    #[test]
    fn previews_keep_complete_numeric_sentences_and_words() {
        for value in [
            "应付 12345 元",
            "应付 123.45 万元",
            "应付 １２０ 公斤",
            "Due USD 12,345.67",
            "Due -123.45 kg",
            "Due 8.25 %",
        ] {
            for limit in 1..value.chars().count() {
                let preview = safe_preview(value, limit).unwrap_or("");
                assert!(value.starts_with(preview) && preview.chars().count() <= limit);
                assert!(
                    !preview.chars().any(char::is_numeric),
                    "{value:?} ({limit}) -> {preview:?}"
                );
            }
            assert_eq!(safe_preview(value, value.chars().count()), Some(value));
        }
        let sentence = "应付 12345 元。";
        assert_eq!(
            safe_preview("应付 12345 元。验收后支付", sentence.chars().count()),
            Some(sentence)
        );
        let sentence = "Paid USD 1,234.50.";
        assert_eq!(
            safe_preview("Paid USD 1,234.50. More details follow.", sentence.len()),
            Some(sentence)
        );
        assert_eq!(safe_preview("Review pending approval", 10), Some("Review"));
        assert_eq!(safe_preview("Quarterly financial review", 5), Some("Quart"));
        assert_eq!(safe_preview("12345 kg", 5), None);
        assert_eq!(safe_preview("Freight\t12345 USD", 13), None);
    }

    #[test]
    fn numeric_periods_preserve_utf8_boundaries_and_sentence_fallback() {
        for (line, expected) in [
            ("甲1 . Next", None),
            ("前文。甲1 . Next", Some("前文。")),
            ("Paid 甲1 . Next", Some("Paid")),
            ("甲 1. Next", Some("甲 1.")),
            ("A1 . Next", Some("A1 .")),
            ("1. Next", None),
        ] {
            let cut = line.strip_suffix(" Next").unwrap().chars().count();
            assert_eq!(safe_preview(line, cut), expected, "{line}");
        }
    }

    #[test]
    fn oversized_numbered_line_never_publishes_a_partial_claim() {
        let (text, sources, partial) = excerpt(1, &[1], 60_000, |_| Ok("1. ".repeat(20_001)));
        assert!(partial);
        assert!(text.is_empty() && sources.is_empty());
    }

    #[test]
    fn dense_pages_are_extracted_once_and_keep_late_fitting_lines() {
        let mut calls = Vec::new();
        let (text, sources, partial) = excerpt(7, &[1, 7, 3], 35, |number| {
            calls.push(number);
            Ok(match number {
                1 => format!(
                    "{}cover note",
                    "a long line that does not fit the character limit\n".repeat(3000)
                ),
                7 => "Final 4817 USD".to_string(),
                _ => "On review".to_string(),
            })
        });
        assert_eq!(calls, [1, 7, 3]);
        assert!(partial);
        assert_eq!(text, "cover note\nFinal 4817 USD\nOn review");
        assert_eq!(sources, calls);
    }
}
