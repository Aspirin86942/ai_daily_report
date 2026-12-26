use super::common::{
    check_time, is_attention_fact, matches_label, preview_metadata, LightTextError,
    LightTextWarning, Selection, TextOutcome,
};
use super::daily_text::audited_text;
use super::windows::RawExcerpt;
use crate::contract::{
    column_label, AuditTextBuilder, ContentUnitKind, SourceRange, SourceRangeUnit,
    CHINESE_TOTAL_LABELS, MAX_CONTENT_UNITS, MAX_RANGES_PER_UNIT, MAX_READ_RANGES,
};
use std::borrow::Cow;
use std::fmt::Write;
use std::ops::Range;
use std::time::Instant;

const LEGACY_CSV_FIELD_SIZE_LIMIT: usize = 131_072;

struct Record {
    text: Range<usize>,
    kind: ContentUnitKind,
    slot: usize,
    cost: u64,
    header: Option<usize>,
    units: Option<usize>,
    priority: u8,
}

fn is_unit_row<'a>(label: &str, mut fields: impl Iterator<Item = &'a str>) -> bool {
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
    match (value.trim(), fields.next()) {
        ("", Some(unit)) => fields.next().is_none() && matches_label(unit, &units),
        ("", None) => false,
        (_, next) => next.is_none(),
    }
}

fn is_total_row(label: &str) -> bool {
    let label = label.trim_end_matches([':', '：']).trim_end();
    CHINESE_TOTAL_LABELS
        .iter()
        .any(|word| label.ends_with(word))
        || matches_label(label, &["total", "subtotal", "grand total"])
}

fn section_header(row: &[Cow<'_, str>], columns: &[&str]) -> bool {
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
            .is_some_and(|old| name.eq_ignore_ascii_case(old))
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
    let (cells, rows) = match parse_csv(input, LEGACY_CSV_FIELD_SIZE_LIMIT, raw.truncated, deadline)
    {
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

    let mut preview = CsvPreview::from_rows((cells, rows), deadline)?;
    let selection = preview.select(max_chars, deadline)?;
    let meta = preview_metadata("CSV preview", raw.source, raw.truncated);
    let include_meta = (meta.chars().count() as u64) < selection.remaining;
    if include_meta {
        builder.push(&meta, ContentUnitKind::Heading, vec![]);
    }
    let omitted = preview.write(&mut builder, &selection, include_meta);
    let (content, audit, truncated) = builder.finish_with_omissions(raw.truncated || omitted);
    Ok((content, truncated, None, audit))
}

// 记录中的字节范围只对应这份正文，选择与输出必须使用同一组记录。
struct CsvPreview {
    body: String,
    records: Vec<Record>,
}

impl CsvPreview {
    fn from_rows(
        (cells, rows): CsvRows<'_>,
        deadline: Option<Instant>,
    ) -> Result<Self, LightTextError> {
        let mut records: Vec<Record> = Vec::with_capacity(rows.len());
        let field_bytes: usize = cells.iter().map(|field| field.len()).sum();
        let mut body = String::with_capacity(field_bytes + rows.len() * 12);
        let mut header: Option<usize> = None;
        let mut columns = Vec::new();
        let mut units = None;
        let mut after_fact = false;
        for (index, range) in rows.iter().enumerate() {
            check_time(deadline)?;
            let row = &cells[range.clone()];
            let mut fields = row.iter().map(|s| s.trim()).filter(|s| !s.is_empty());
            let label = fields.next().unwrap_or_default();
            let unit = is_unit_row(label, fields);
            let is_header = !unit && (columns.is_empty() || section_header(row, &columns));
            if is_header {
                columns.clear();
                columns.extend(row.iter().map(|cell| column_label(cell)));
            }
            let kind = if label.is_empty() {
                ContentUnitKind::Placeholder
            } else if unit {
                ContentUnitKind::Unit
            } else if is_header {
                let repeated = header.replace(index).filter(|&previous| {
                    let between = &records[previous + 1..];
                    // 前面的重复列名仍保留原文与行号，但不再随每条数据重复传递。
                    // 比较解析后的单元格，避免把分隔符不同的多层表头误合并。
                    (between.is_empty()
                        || between
                            .iter()
                            .any(|r| r.kind == ContentUnitKind::Placeholder))
                        && !between.iter().any(|r| r.kind.is_usable())
                        && &cells[rows[previous].clone()] == row
                });
                if let Some(previous) = repeated {
                    records[previous].kind = ContentUnitKind::Placeholder;
                }
                ContentUnitKind::TableHeader
            } else if is_total_row(label) {
                ContentUnitKind::Total
            } else {
                ContentUnitKind::TableRow
            };
            if kind != ContentUnitKind::Placeholder {
                if after_fact && !kind.is_usable() {
                    units = None;
                }
                after_fact = kind.is_usable();
            }
            let slot = if kind == ContentUnitKind::Unit {
                *units.get_or_insert(index)
            } else {
                index
            };
            if index > 0 {
                body.push('\n');
            }
            let start = body.len();
            if is_header {
                body.push_str("header: ");
            } else {
                write!(body, "row {index}: ").unwrap();
            }
            for (i, cell) in row.iter().enumerate() {
                if i != 0 {
                    body.push_str(" | ");
                }
                body.push_str(cell.trim());
            }
            body.truncate(body.trim_end().len());
            let text = &body[start..];
            records.push(Record {
                cost: 0,
                text: start..body.len(),
                kind,
                slot,
                header,
                units,
                priority: match kind {
                    ContentUnitKind::Total => 0,
                    ContentUnitKind::TableRow if is_attention_fact(text) => 1,
                    _ => 3,
                },
            });
            // 同一组单位行共享首行的预算和选中状态，保留每条原始记录的位置。
            records[slot].cost += text.chars().count() as u64 + 1;
        }
        Ok(Self { body, records })
    }

    fn select(
        &mut self,
        max_chars: u64,
        deadline: Option<Instant>,
    ) -> Result<Selection, LightTextError> {
        let records = &mut self.records;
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
            let blanks =
                (0..records.len()).filter(|&i| records[i].kind == ContentUnitKind::Placeholder);
            for i in order.into_iter().chain(blanks) {
                check_time(deadline)?;
                let row = &records[i];
                let context = row.header.into_iter().chain(row.units);
                if row.kind != ContentUnitKind::Placeholder
                    || context.clone().all(|i| selection.kept[i])
                {
                    selection.keep(context.chain([i]), |i| records[i].cost);
                }
            }
        }

        Ok(selection)
    }

    fn write(
        &self,
        builder: &mut AuditTextBuilder,
        selection: &Selection,
        include_meta: bool,
    ) -> bool {
        let Self { body, records } = self;
        let mut kept: Vec<_> = (0..records.len())
            .filter(|&i| selection.kept[records[i].slot])
            .collect();
        if kept.len() + usize::from(include_meta) > MAX_CONTENT_UNITS {
            kept.retain(|&i| records[i].kind != ContentUnitKind::Placeholder);
        }
        let omitted = kept.len() != records.len();
        // Short CSVs retain one unit per record. Large ones may pack complete data records,
        // with their original row numbers and exact (possibly disjoint) source ranges.
        let structural = |i: usize| !records[i].kind.is_usable();
        let available = MAX_CONTENT_UNITS - usize::from(include_meta);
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
            let text = if ranges.len() == 1 {
                Cow::Borrowed(&body[records[first].text.start..records[kept[end - 1]].text.end])
            } else {
                Cow::Owned(
                    group
                        .iter()
                        .map(|&i| &body[records[i].text.clone()])
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            };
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
        omitted
    }
}

type CsvRows<'a> = (Vec<Cow<'a, str>>, Vec<Range<usize>>);

// Report each token's byte end. Both window selection and field decoding must agree on
// literal quotes, escaped quotes, quoted newlines and CRLF.
pub(super) fn parse_csv(
    input: &str,
    limit: usize,
    partial: bool,
    deadline: Option<Instant>,
) -> Result<CsvRows<'_>, LightTextError> {
    #[derive(PartialEq)]
    enum Field {
        Start,
        Unquoted,
        Quoted,
        Closed,
    }
    // A discarded tail can contain millions of separators. Find its boundary without
    // allocating fields or rejecting errors in that unfinished logical record.
    let input = if partial {
        &input[..input.rfind('\n').map_or(0, |i| i + 1)]
    } else {
        input
    };
    let final_lf = (!partial && !input.is_empty() && !input.ends_with('\n')).then_some(b'\n');
    let mut rows = Vec::new();
    let mut cells = Vec::new();
    let mut state = Field::Start;
    let (mut start, mut escaped, mut row) = (0, 0, 0);
    let mut invalid = false;
    for (end, byte) in input.bytes().chain(final_lf).enumerate() {
        if end % 8192 == 0 {
            check_time(deadline)?;
        }
        match byte {
            b'"' if state != Field::Unquoted => {
                escaped += usize::from(state == Field::Closed);
                state = if state == Field::Quoted {
                    Field::Closed
                } else {
                    Field::Quoted
                };
                continue;
            }
            _ if state == Field::Quoted => continue,
            b'\r' if input.as_bytes().get(end + 1) == Some(&b'\n') => continue,
            b',' | b'\n' => {}
            _ => {
                invalid |= byte == b'\r' || state == Field::Closed;
                state = Field::Unquoted;
                continue;
            }
        }
        invalid |= cells.len() >= 65_536 || rows.len() >= 16_384 || cells.len() - row >= 1024;
        if !invalid {
            let mut value = input[start..end].trim_end_matches('\r');
            if state == Field::Closed {
                value = &value[1..value.len() - 1];
            }
            if value.len() > limit && value.chars().count() - escaped > limit {
                invalid = true;
            } else if escaped == 0 {
                cells.push(Cow::Borrowed(value));
            } else {
                cells.push(Cow::Owned(value.replace("\"\"", "\"")));
            }
        }
        if invalid && (!partial || byte == b'\n') {
            return Err(LightTextError::DecodeFailed);
        }
        if byte == b'\n' {
            rows.push(row..cells.len());
            row = cells.len();
        }
        state = Field::Start;
        start = end + 1;
        escaped = 0;
    }
    if !partial && state == Field::Quoted {
        return Err(LightTextError::DecodeFailed);
    }
    cells.truncate(row);
    Ok((cells, rows))
}
