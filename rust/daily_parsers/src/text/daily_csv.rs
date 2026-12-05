use super::common::{
    check_time, column_label, is_attention_fact, matches_label, preview_metadata, LightTextError,
    LightTextWarning, Selection, TextOutcome,
};
use super::daily_text::audited_text;
use super::windows::RawExcerpt;
use crate::contract::{
    AuditTextBuilder, ContentUnitKind, SourceRange, SourceRangeUnit, MAX_CONTENT_UNITS,
    MAX_RANGES_PER_UNIT, MAX_READ_RANGES,
};
use std::time::Instant;

const LEGACY_CSV_FIELD_SIZE_LIMIT: usize = 131_072;

struct Record {
    text: String,
    cost: u64,
    kind: ContentUnitKind,
    header: Option<usize>,
    units: std::ops::Range<usize>,
    priority: u8,
}

fn is_unit_row(label: &str, cells: &[String]) -> bool {
    let (key, value) = label.split_once([':', '：']).unwrap_or((label, ""));
    let units = [
        "元",
        "万元",
        "亿元",
        "人民币",
        "美元",
        "港元",
        "欧元",
        "千元",
        "件",
        "台",
        "吨",
        "人",
        "小时",
        "天",
        "%",
        "kg",
        "usd",
        "cny",
        "rmb",
    ];
    if !matches_label(
        key.trim(),
        &["单位", "金额单位", "计量单位", "币种", "unit", "units"],
    ) {
        return false;
    }
    let mut fields = cells
        .iter()
        .map(|cell| cell.trim())
        .filter(|cell| !cell.is_empty())
        .skip(1);
    match (value.trim(), fields.next()) {
        ("", Some(unit)) => fields.next().is_none() && matches_label(unit, &units),
        ("", None) => false,
        (_, next) => next.is_none(),
    }
}

fn is_total_row(label: &str) -> bool {
    let label = label.trim_end_matches([':', '：']).trim_end();
    ["合计", "总计", "小计", "总额"]
        .iter()
        .any(|word| label.ends_with(word))
        || matches_label(label, &["total", "subtotal", "grand total"])
}

fn section_header(row: &[String], columns: &[String]) -> bool {
    // A later header needs corroborating column labels. Data may legitimately
    // repeat a single label (for example "单位") alongside an amount.
    const LABELS: &[&str] = &[
        "项目",
        "项目名称",
        "名称",
        "人员",
        "姓名",
        "部门",
        "单位",
        "日期",
        "数量",
        "金额",
        "工时",
        "单价",
        "余额",
        "差额",
        "负责人",
        "状态",
        "备注",
        "序号",
        "item",
        "name",
        "amount",
        "quantity",
        "hours",
        "date",
        "unit",
    ];
    let mut matches = 0;
    for (i, cell) in row.iter().enumerate() {
        let name = column_label(cell);
        if name.is_empty() {
            continue;
        }
        if cell.trim().parse::<f64>().is_ok() {
            return false;
        }
        if columns
            .get(i)
            .is_some_and(|old| name.eq_ignore_ascii_case(column_label(old)))
            || matches_label(name, LABELS)
        {
            matches += 1;
        } else {
            return false;
        }
    }
    matches >= 2
}

fn csv_range(start: usize, end: usize) -> SourceRange {
    SourceRange::new(
        SourceRangeUnit::CsvRecord,
        start as u64 + 1,
        end as u64 + 1,
        None,
    )
}

pub(super) fn audited_csv(
    raw: &RawExcerpt,
    max_chars: u64,
    deadline: Option<Instant>,
) -> Result<TextOutcome, LightTextError> {
    let input = raw.text.trim_start_matches('\u{feff}');
    let rows = match parse_csv(input, LEGACY_CSV_FIELD_SIZE_LIMIT, raw.truncated, deadline) {
        Ok(rows) => rows,
        Err(LightTextError::TimedOut) => return Err(LightTextError::TimedOut),
        Err(_) => {
            return audited_text(
                std::slice::from_ref(raw),
                max_chars,
                false,
                Some(LightTextWarning::CsvPreviewFallback),
                deadline,
            );
        }
    };

    let mut builder = AuditTextBuilder::new(max_chars, "csv");
    builder.set_encoding(raw.encoding);
    if let Some(range) = raw.byte_range() {
        builder.read(range);
    }
    // Keep the original per-record read evidence for small files. Consecutive records
    // form one exact half-open range when listing them would exhaust the audit limit.
    if rows.len() < MAX_READ_RANGES {
        for index in 0..rows.len() {
            builder.read(csv_range(index, index + 1));
        }
    } else {
        builder.read(csv_range(0, rows.len()));
    }

    let mut records = Vec::with_capacity(rows.len());
    let mut header = None;
    let mut columns = Vec::new();
    let mut units = 0..0;
    let mut after_fact = false;
    for (index, row) in rows.into_iter().enumerate() {
        check_time(deadline)?;
        let label = row
            .iter()
            .map(|s| s.trim())
            .find(|s| !s.is_empty())
            .unwrap_or("");
        let kind = if is_unit_row(label, &row) {
            if after_fact {
                units.start = index;
            }
            units.end = index + 1;
            after_fact = false;
            ContentUnitKind::Unit
        } else if header.is_none() || section_header(&row, &columns) {
            if after_fact {
                units = index..index;
            }
            header = Some(index);
            after_fact = false;
            ContentUnitKind::TableHeader
        } else if is_total_row(label) {
            ContentUnitKind::Total
        } else {
            ContentUnitKind::TableRow
        };
        after_fact |= kind.is_usable();
        let prefix = if kind == ContentUnitKind::TableHeader {
            "header: ".into()
        } else {
            format!("row {index}: ")
        };
        let mut text = prefix + &format_csv_row(&row);
        if kind == ContentUnitKind::TableHeader {
            columns = row;
        }
        text.truncate(text.trim_end().len());
        let priority = if kind == ContentUnitKind::Total {
            0
        } else if is_attention_fact(&text) {
            1
        } else {
            3
        };
        records.push(Record {
            cost: text.chars().count() as u64 + 1,
            text,
            kind,
            header,
            units: units.clone(),
            priority,
        });
    }
    // CSV packs selected rows into the output unit limit after selection.
    let mut selection = Selection::new(records.len(), max_chars.saturating_add(1), usize::MAX);
    if !selection.keep(0..records.len(), |i| records[i].cost) {
        let mut order: Vec<_> = (0..records.len())
            .filter(|&i| records[i].kind.is_usable())
            .collect();
        if let Some(&last) = order.last() {
            records[last].priority = records[last].priority.min(2);
        }
        order.sort_by_key(|&i| records[i].priority);
        for i in order {
            check_time(deadline)?;
            let needed = records[i]
                .header
                .into_iter()
                .chain(
                    records[i]
                        .units
                        .clone()
                        .filter(|&n| records[n].kind == ContentUnitKind::Unit),
                )
                .chain([i]);
            selection.keep(needed, |i| records[i].cost);
        }
    }

    let meta = preview_metadata("CSV preview", raw.source, raw.truncated);
    let include_meta = (meta.chars().count() as u64) < selection.remaining;
    if include_meta {
        builder.push(&meta, ContentUnitKind::Heading, vec![]);
    }
    let kept: Vec<_> = (0..records.len()).filter(|&i| selection.kept[i]).collect();
    let omitted = kept.len() != records.len();
    write_records(&mut builder, &records, &kept, usize::from(include_meta));
    let (content, audit, bounded) = builder.finish();
    Ok((content, raw.truncated || omitted || bounded, None, audit))
}

fn write_records(
    builder: &mut AuditTextBuilder,
    records: &[Record],
    kept: &[usize],
    metadata: usize,
) {
    // Short CSVs retain one unit per record. Large ones may pack complete data records,
    // with their original row numbers and exact (possibly disjoint) source ranges.
    let structural = |i: usize| !records[i].kind.is_usable();
    let available = MAX_CONTENT_UNITS - metadata;
    let last_fact = kept.iter().rfind(|&&i| !structural(i)).copied();
    let mut single: Vec<_> = kept
        .iter()
        .map(|&i| structural(i) || records[i].priority < 3 || Some(i) == last_fact)
        .collect();
    // Reserve a unit per important fact, plus at least one for each intervening
    // run of ordinary rows. If this itself exceeds the limit, only headers and
    // units must be singletons. Every data record still carries its own number.
    let mut pack = 1;
    if kept.len() > available {
        for protect_signals in [true, false] {
            if !protect_signals {
                single = kept.iter().map(|&i| structural(i)).collect();
            }
            let singles = single.iter().filter(|&&s| s).count();
            let runs = single.chunk_by(|a, b| a == b).filter(|run| !run[0]).count();
            let normal = kept.len() - singles;
            pack = normal
                .div_ceil(available.saturating_sub(singles + runs).max(1))
                .max(1);
            if singles + runs <= available {
                break;
            }
        }
    }
    let mut cursor = 0;
    while cursor < kept.len() {
        let first = kept[cursor];
        let mut end = cursor + 1;
        let mut ranges = vec![csv_range(first, first + 1)];
        if !single[cursor] {
            while end < kept.len() && end - cursor < pack && !single[end] {
                let next = kept[end];
                if next == kept[end - 1] + 1 {
                    ranges.last_mut().unwrap().end = next as u64 + 2;
                } else if ranges.len() < MAX_RANGES_PER_UNIT {
                    ranges.push(csv_range(next, next + 1));
                } else {
                    break;
                }
                end += 1;
            }
        }
        let group = &kept[cursor..end];
        let text = group
            .iter()
            .map(|&i| records[i].text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let kind = if group
            .iter()
            .all(|&i| records[i].kind == records[first].kind)
        {
            records[first].kind
        } else {
            ContentUnitKind::TableRow
        };
        builder.push(&text, kind, ranges);
        cursor = end;
    }
}

fn format_csv_row(row: &[String]) -> String {
    row.iter()
        .map(|cell| cell.trim())
        .collect::<Vec<_>>()
        .join(" | ")
}

enum CsvToken {
    Value(char),
    FieldEnd,
    RowEnd,
    Invalid,
}

// Report each token's byte end. Both window selection and field decoding must agree on
// literal quotes, escaped quotes, quoted newlines and CRLF.
fn csv_tokens(input: &str) -> impl Iterator<Item = (usize, CsvToken)> + '_ {
    #[derive(PartialEq)]
    enum Field {
        Start,
        Unquoted,
        Quoted,
        Closed,
    }
    let mut state = Field::Start;
    let mut chars = input.chars();
    std::iter::from_fn(move || loop {
        let Some(ch) = chars.next() else {
            return (std::mem::replace(&mut state, Field::Start) == Field::Quoted)
                .then_some((input.len(), CsvToken::Invalid));
        };
        let token = match ch {
            '"' if state == Field::Start => {
                state = Field::Quoted;
                continue;
            }
            '"' if state == Field::Quoted => {
                if !chars.as_str().starts_with('"') {
                    state = Field::Closed;
                    continue;
                }
                chars.next();
                CsvToken::Value('"')
            }
            _ if state == Field::Quoted => CsvToken::Value(ch),
            ',' => {
                state = Field::Start;
                CsvToken::FieldEnd
            }
            '\r' if !chars.as_str().starts_with('\n') => {
                state = Field::Unquoted;
                CsvToken::Invalid
            }
            '\r' | '\n' => {
                if ch == '\r' {
                    chars.next();
                }
                state = Field::Start;
                CsvToken::RowEnd
            }
            _ if state == Field::Closed => {
                state = Field::Unquoted;
                CsvToken::Invalid
            }
            _ => {
                state = Field::Unquoted;
                CsvToken::Value(ch)
            }
        };
        return Some((input.len() - chars.as_str().len(), token));
    })
}

pub(super) fn parse_csv(
    input: &str,
    limit: usize,
    partial: bool,
    deadline: Option<Instant>,
) -> Result<Vec<Vec<String>>, LightTextError> {
    // A discarded tail can contain millions of separators. Find its boundary without
    // allocating fields or rejecting errors in that unfinished logical record.
    let input = if partial {
        let mut end = 0;
        for (index, (position, token)) in csv_tokens(input).enumerate() {
            if index % 8192 == 0 {
                check_time(deadline)?;
            }
            if matches!(token, CsvToken::RowEnd) {
                end = position;
            }
        }
        &input[..end]
    } else {
        input
    };
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut field_chars = 0;
    let mut row_start = 0;
    let mut fields = 0;
    for (index, (end, token)) in csv_tokens(input).enumerate() {
        if index % 8192 == 0 {
            check_time(deadline)?;
        }
        match token {
            CsvToken::Value(ch) if field_chars < limit => {
                field.push(ch);
                field_chars += 1;
            }
            CsvToken::Invalid | CsvToken::Value(_) => return Err(LightTextError::DecodeFailed),
            CsvToken::FieldEnd | CsvToken::RowEnd => {
                fields += 1;
                if fields > 65_536 || rows.len() >= 16_384 || row.len() >= 1024 {
                    return Err(LightTextError::DecodeFailed);
                }
                row.push(std::mem::take(&mut field));
                field_chars = 0;
                if matches!(token, CsvToken::RowEnd) {
                    rows.push(std::mem::take(&mut row));
                    row_start = end;
                }
            }
        }
    }
    if row_start < input.len() {
        if row.len() >= 1024 || rows.len() >= 16_384 || fields >= 65_536 {
            return Err(LightTextError::DecodeFailed);
        }
        row.push(field);
        rows.push(row);
    }
    Ok(rows)
}
