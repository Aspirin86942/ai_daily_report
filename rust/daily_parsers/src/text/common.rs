use crate::contract::ParsedContentAudit;
use std::time::Instant;
use thiserror::Error;

pub const MAX_TEXT_WINDOW_BYTES: u64 = 2 * 1024 * 1024;
pub(super) type TextOutcome = (String, bool, Option<LightTextWarning>, ParsedContentAudit);

// Charge dependent headings and rows together. A unit already kept is free.
pub(super) struct Selection {
    pub(super) kept: Vec<bool>,
    pub(super) remaining: u64,
    pub(super) slots: usize,
}

impl Selection {
    pub(super) fn new(count: usize, remaining: u64, slots: usize) -> Self {
        Self {
            kept: vec![false; count],
            remaining,
            slots,
        }
    }

    pub(super) fn keep(
        &mut self,
        group: impl Iterator<Item = usize> + Clone,
        cost_of: impl Fn(usize) -> u64,
    ) -> bool {
        let (cost, slots) = group
            .clone()
            .filter(|&i| !self.kept[i])
            .fold((0, 0), |(cost, slots), i| (cost + cost_of(i), slots + 1));
        if cost > self.remaining || slots > self.slots {
            return false;
        }
        for i in group {
            self.kept[i] = true;
        }
        self.remaining -= cost;
        self.slots -= slots;
        true
    }
}

pub(super) fn matches_label(value: &str, labels: &[&str]) -> bool {
    labels.iter().any(|label| value.eq_ignore_ascii_case(label))
}

pub(super) fn column_label(cell: &str) -> &str {
    cell.split(['(', '（']).next().unwrap_or("").trim()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LightTextWarning {
    JsonPreviewFallback,
    CsvPreviewFallback,
}

impl LightTextWarning {
    pub const fn code(self) -> &'static str {
        match self {
            Self::JsonPreviewFallback => "JSON_PREVIEW_FALLBACK",
            Self::CsvPreviewFallback => "CSV_PREVIEW_FALLBACK",
        }
    }
}

#[derive(Debug, Clone, Copy, Error, PartialEq, Eq)]
pub enum LightTextError {
    #[error("light-text parser profile is invalid")]
    InvalidProfile,
    #[error("file extension is not supported by light-text parser")]
    UnsupportedExtension,
    #[error("file exceeds the configured size limit")]
    FileTooLarge,
    #[error("file metadata could not be read")]
    MetadataFailed,
    #[error("file content could not be read")]
    ReadFailed,
    #[error("file content is not valid UTF-8")]
    DecodeFailed,
    #[error("light-text parser reached its deadline")]
    TimedOut,
}
pub(super) fn check_time(deadline: Option<Instant>) -> Result<(), LightTextError> {
    if deadline.is_some_and(|end| Instant::now() >= end) {
        return Err(LightTextError::TimedOut);
    }
    Ok(())
}

/// The same complete lines and sentences are used by both daily parsing and excerpt allocation.
/// A table line and a decimal value stay intact. Returned slices retain their original offsets.
pub fn text_segments(text: &str, include_final_fragment: bool) -> impl Iterator<Item = &str> {
    let mut lines = text.split_inclusive('\n').peekable();
    let mut start = 0;
    std::iter::from_fn(move || {
        let first = lines.next()?;
        let trimmed = first.trim_start();
        let atomic = trimmed.starts_with('#')
            || first.contains('|')
            || first.contains('\t')
            || (trimmed.starts_with(['页', 'h', 'H', 'f', 'F'])
                && label_value(trimmed, &["页眉", "页脚", "header", "footer"]).is_some());
        let mut end = start + first.len();
        if !atomic && !trimmed.is_empty() {
            while let Some(next) = lines.next_if(|next| {
                qualifying_continuation(next.trim_start()) && !next.contains(['|', '\t'])
            }) {
                end += next.len();
            }
        }
        let line = &text[start..end];
        start = end;
        Some((line, atomic))
    })
    .flat_map(move |(line, atomic_line)| {
        let mut rest = line;
        std::iter::from_fn(move || {
            if rest.is_empty() {
                return None;
            }
            if !atomic_line {
                let mut chars = rest.chars();
                while let Some(ch) = chars.next() {
                    let after = chars.as_str();
                    let end = match ch {
                        '。' | '！' | '？' => true,
                        '!' | '?' => after.starts_with(char::is_whitespace),
                        '.' if after.starts_with(char::is_whitespace) => {
                            // Keep initials, abbreviated names and numbered items with the
                            // words they qualify. Decimal points never precede whitespace.
                            rest[..rest.len() - after.len() - 1]
                                .split_whitespace()
                                .next_back()
                                .is_some_and(|word| {
                                    let abbreviation = word.contains('.')
                                        || (word.len() <= 3
                                            && word.bytes().all(|b| b.is_ascii_alphabetic()));
                                    !(abbreviation || word.ends_with(|c: char| c.is_ascii_digit()))
                                })
                        }
                        _ => false,
                    };
                    if end {
                        let next =
                            after.trim_start_matches(['。', '！', '？', '”', '’', '」', '』']);
                        if qualifying_continuation(next.trim_start()) {
                            chars = next.chars();
                            continue;
                        }
                        let (part, tail) = rest.split_at(rest.len() - next.len());
                        rest = tail;
                        return Some(part);
                    }
                }
            }
            let part = std::mem::take(&mut rest);
            (include_final_fragment || line.ends_with('\n')).then_some(part)
        })
    })
}

fn qualifying_continuation(text: &str) -> bool {
    ["但", "否则", "除非", "仅当", "例外", "除外", "前提是"]
        .iter()
        .any(|s| text.starts_with(s))
        || ["unless ", "except ", "but ", "only if "]
            .iter()
            .any(|s| starts_ascii_case_insensitive(text, s))
}

fn starts_ascii_case_insensitive(text: &str, marker: &str) -> bool {
    text.get(..marker.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(marker))
}

/// Signals on the actual fact, independent of row numbers, dates or column headings.
pub fn is_attention_fact(text: &str) -> bool {
    priority_marker(text, false)
}

pub(super) fn priority_marker(text: &str, prose: bool) -> bool {
    type Bucket = Vec<(&'static str, bool)>;
    fn bucket(ch: char) -> usize {
        ch.to_ascii_lowercase() as usize % 256
    }
    static MARKERS: std::sync::LazyLock<[Bucket; 256]> = std::sync::LazyLock::new(|| {
        let signals = [
            "异常",
            "失败",
            "错误",
            "风险",
            "告警",
            "下一步",
            "待办",
            "待处理",
            "阻塞",
            "合计",
            "小计",
            "总计",
            "exception",
            "error",
            "failed",
            "next step",
            "todo",
            "#ref!",
            "#value!",
            "#div/0!",
        ];
        let conditions = [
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
        ];
        let mut buckets = std::array::from_fn(|_| Bucket::new());
        for (words, prose_only) in [(&signals[..], false), (&conditions[..], true)] {
            for &word in words {
                buckets[bucket(word.chars().next().unwrap())].push((word, prose_only));
            }
        }
        buckets
    });
    let markers = &*MARKERS;
    text.char_indices().any(|(at, ch)| {
        if matches!(ch, '-' | '−' | '－') {
            return !text[..at].ends_with(|c: char| c.is_ascii_alphanumeric())
                && text[at + ch.len_utf8()..].starts_with(|c: char| c.is_ascii_digit());
        }
        markers[bucket(ch)].iter().any(|&(word, prose_only)| {
            if prose_only {
                prose && text[at..].starts_with(word)
            } else {
                starts_ascii_case_insensitive(&text[at..], word)
            }
        })
    })
}

pub(super) fn markdown_separator(text: &str) -> bool {
    text.contains('|')
        && text.trim_matches('|').split('|').all(|cell| {
            let value = cell.trim();
            value.chars().filter(|ch| *ch == '-').count() >= 3
                && value.chars().all(|ch| matches!(ch, '-' | ':' | ' '))
        })
}

pub(super) fn preview_metadata(title: &str, excerpt_source: &str, truncated: bool) -> String {
    format!("{title}\nexcerpt_source: {excerpt_source}\ntruncated: {truncated}")
}

pub(super) fn label_value<'a>(text: &'a str, labels: &[&str]) -> Option<&'a str> {
    let (key, value) = text.split_once([':', '：'])?;
    matches_label(key.trim(), labels).then(|| value.trim())
}
