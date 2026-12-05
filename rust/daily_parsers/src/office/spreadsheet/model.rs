use crate::contract::{
    ContentUnitKind, SourceRange, SourceRangeUnit, MAX_CONTENT_UNITS, MAX_RANGES_PER_UNIT,
    MAX_RANGE_LABEL_CHARS,
};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

pub(in crate::office) const DIRECTORY_LIMIT: usize = 1024;
pub(in crate::office) const MAX_SAMPLE_CELLS: usize = 180_000;
const PROBE_LIMIT: usize = 32;

#[derive(Debug, Clone)]
pub(in crate::office) struct XlsxBudget {
    pub(in crate::office) deadline: Instant,
    pub(in crate::office) max_sheets: usize,
    pub(in crate::office) max_rows: usize,
    pub(in crate::office) max_columns: usize,
    pub(in crate::office) max_chars: usize,
}

#[derive(Debug)]
pub(in crate::office) struct PreviewSheet {
    pub(super) name: String,
    pub(super) rows: Vec<Vec<String>>,
    pub(super) columns: Vec<usize>,
    pub(super) row_numbers: Vec<u64>,
    pub(super) total_rows: BTreeSet<u64>,
    pub(super) formula_rows: BTreeSet<u64>,
    pub(super) priority: u8,
    pub(super) truncated: bool,
}

pub(super) struct XlsxRow {
    pub(super) text: String,
    pub(super) kind: ContentUnitKind,
    pub(super) ranges: Vec<SourceRange>,
    pub(super) separator: Option<String>,
    pub(super) cells: Vec<String>,
}

impl XlsxRow {
    pub(super) fn chars(&self) -> usize {
        self.text.chars().count() + 1 + self.separator.as_ref().map_or(0, |s| s.chars().count() + 1)
    }
}

pub(super) fn column_name(mut column: usize) -> String {
    let mut letters = Vec::new();
    while column > 0 {
        column -= 1;
        letters.push(char::from(b'A' + (column % 26) as u8));
        column /= 26;
    }
    letters.into_iter().rev().collect()
}

pub(super) fn cell_ranges(
    name: &str,
    row: u64,
    columns: &[usize],
    cells: &[String],
) -> Vec<SourceRange> {
    let mut result: Vec<SourceRange> = Vec::new();
    for (&column, cell) in columns.iter().zip(cells) {
        if cell.is_empty() {
            continue;
        }
        let start = column as u64;
        if let Some(last) = result.last_mut().filter(|r| r.column_end == Some(start)) {
            last.column_end = Some(start + 1);
        } else {
            let mut range = SourceRange::new(
                SourceRangeUnit::SheetRow,
                row,
                row + 1,
                Some(name.to_owned()),
            );
            range.column_start = Some(start);
            range.column_end = Some(start + 1);
            result.push(range);
        }
    }
    result
}

pub(super) fn positioned_values(
    sheet: &PreviewSheet,
    number: u64,
    cells: &[String],
    kind: ContentUnitKind,
    header: Option<&XlsxRow>,
    unit: Option<&XlsxRow>,
    unit_columns: &[Option<usize>],
) -> Vec<XlsxRow> {
    let mut rows = Vec::new();
    let cell_range = |row, column, value: &String| {
        cell_ranges(&sheet.name, row, &[column], std::slice::from_ref(value))
    };
    let key = cells.first().filter(|v| {
        total(v)
            || exception(v)
            || (sheet.columns[0] == 1 && !v.is_empty() && v.parse::<f64>().is_err())
    });
    for (index, value) in cells
        .iter()
        .enumerate()
        .filter(|(i, v)| (*i != 0 || key.is_none()) && !v.is_empty())
    {
        let col = sheet.columns[index];
        let letter = column_name(col);
        let mut ranges = cell_range(number, col, value);
        let mut field = String::new();
        if let Some(h) = header {
            if let Some(name) = h.cells.get(index).filter(|s| !s.is_empty()) {
                field = format!(" {name}");
                let row = h.ranges[0].start;
                ranges.extend(cell_range(row, col, name));
            }
        }
        let mut text = format!("{letter}{number}{field} = {value}");
        if let Some(key) = key {
            text.push_str(&format!(
                "（{}{number} {key}）",
                column_name(sheet.columns[0])
            ));
            ranges.extend(cell_range(number, sheet.columns[0], key));
        }
        if let (Some(units), Some(&Some(column))) = (unit, unit_columns.get(index)) {
            let label = &units.cells[column];
            text.push_str(&format!("（{label}）"));
            ranges.extend(cell_range(
                units.ranges[0].start,
                sheet.columns[column],
                label,
            ));
        }
        rows.push(XlsxRow {
            text,
            kind,
            ranges,
            separator: None,
            cells: vec![value.clone()],
        });
    }
    rows
}

pub(super) fn exception(value: &str) -> bool {
    if !value
        .bytes()
        .any(|c| c.is_ascii_alphabetic() || !c.is_ascii())
    {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    [
        "异常",
        "差异",
        "逾期",
        "超期",
        "超支",
        "未通过",
        "待核",
        "不符",
        "风险",
        "#REF!",
        "#DIV/0!",
        "#N/A",
        "#VALUE!",
    ]
    .iter()
    .any(|word| value.contains(word))
        || ["exception", "overdue", "variance", "failed"]
            .iter()
            .any(|word| lower.contains(word))
}

fn unit_scope(value: &str) -> Option<&str> {
    let value = value.trim();
    if let Some(note) = value.strip_prefix("Unit:") {
        return (!note.trim().is_empty()).then_some("");
    }
    let (scope, tail) = value.split_once("单位")?;
    let note = tail
        .strip_prefix(['：', ':'])
        .or_else(|| tail.strip_prefix(' '))?;
    (!note.trim().is_empty()).then_some(scope.trim())
}

pub(super) fn unit(value: &str) -> bool {
    unit_scope(value).is_some()
}

// A sheet-wide note can qualify a matching field. A column with its own unit is already explicit.
pub(super) fn applicable_unit(row: &XlsxRow, index: usize, header: &str) -> Option<usize> {
    let header = header.trim();
    if header.is_empty() || header.contains(['(', '（', '[', '【', '/', '%', '％']) {
        return None;
    }
    let aligned_units = row.cells.iter().filter(|s| unit(s)).nth(1).is_some();
    let matches = |column: usize, text: &str| {
        unit_scope(text).is_some_and(|scope| {
            if scope.is_empty() {
                return aligned_units && column == index;
            }
            header == scope
                || header.ends_with(scope)
                || (scope == "金额"
                    && ["预算额", "实付额", "实收额", "单价", "总价", "价款", "余额"]
                        .iter()
                        .any(|suffix| header.ends_with(suffix)))
        })
    };
    if row.cells.get(index).is_some_and(|v| matches(index, v)) {
        return Some(index);
    }
    let mut notes = row.cells.iter().enumerate().filter(|(i, v)| matches(*i, v));
    let note = notes.next()?;
    notes.next().is_none().then_some(note.0)
}

pub(super) fn total(value: &str) -> bool {
    ["合计", "小计", "总计", "总额"]
        .iter()
        .any(|word| value.contains(word))
        || value.trim().eq_ignore_ascii_case("total")
}

fn field_priority(value: &str) -> u8 {
    if exception(value) {
        4
    } else if total(value)
        || ["实付", "实收", "实际", "差额"]
            .iter()
            .any(|word| value.contains(word))
    {
        3
    } else if [
        "单位",
        "金额",
        "余额",
        "状态",
        "结果",
        "数量",
        "进度",
        "负责人",
        "项目",
        "姓名",
    ]
    .iter()
    .any(|word| value.contains(word))
        || ["amount", "status", "unit", "name"]
            .iter()
            .any(|word| value.eq_ignore_ascii_case(word))
    {
        2
    } else {
        0
    }
}

struct SampleRow {
    number: u64,
    cells: Vec<(usize, String)>,
    formula: bool,
    total: bool,
}

// Keep the first structural rows, then source-marked totals/exceptions, then ordinary rows.
// Ties between ordinary rows preserve the original prefix and stable window statistics.
pub(in crate::office) struct SheetSample {
    name: String,
    limit: usize,
    rows: BTreeMap<(u8, u64), SampleRow>,
    seen: usize,
    priority: u8,
    pub truncated: bool,
}

impl SheetSample {
    pub fn new(name: &str, limit: usize) -> Self {
        Self {
            name: name.chars().take(MAX_RANGE_LABEL_CHARS).collect(),
            limit: limit.min(MAX_CONTENT_UNITS),
            rows: BTreeMap::new(),
            seen: 0,
            priority: 0,
            truncated: false,
        }
    }

    pub fn observe(&mut self, number: u64, cells: Vec<(usize, String)>, formula: bool, sum: bool) {
        if cells.is_empty() {
            return;
        }
        let unit = cells.iter().any(|(_, v)| unit(v));
        let total = sum || cells.iter().any(|(_, v)| total(v));
        let special = cells.iter().any(|(_, v)| exception(v));
        let header = self.seen < 8 && is_header_row_values(cells.iter().map(|(_, v)| v.as_str()));
        let priority = if self.seen == 0 || header || unit {
            5
        } else if total {
            4
        } else if special {
            3
        } else {
            1
        };
        self.seen += 1;
        self.priority = self.priority.max(if special || total {
            4
        } else if header {
            2
        } else {
            1
        });
        let order = if priority == 4 || priority == 3 {
            number
        } else {
            u64::MAX - number
        };
        let key = (priority, order);
        if self.rows.len() == self.limit {
            self.truncated = true;
            if self
                .rows
                .first_key_value()
                .is_some_and(|(first, _)| *first >= key)
            {
                return;
            }
            self.rows.pop_first();
        }
        self.rows.insert(
            key,
            SampleRow {
                number,
                cells,
                formula,
                total: sum,
            },
        );
    }

    pub fn finish(self, max_columns: usize, cell_limit: usize) -> PreviewSheet {
        let mut rows: Vec<_> = self.rows.into_values().collect();
        let mut scores: BTreeMap<usize, u8> = BTreeMap::new();
        for row in &rows {
            for (col, value) in &row.cells {
                let score = field_priority(value);
                scores
                    .entry(*col)
                    .and_modify(|s| *s = (*s).max(score))
                    .or_insert(score);
            }
        }
        let first = scores.keys().next().copied();
        let mut columns: Vec<_> = scores.keys().copied().collect();
        columns.sort_by_key(|c| (Some(*c) != first, Reverse(scores[c]), *c));
        let mut truncated = self.truncated || columns.len() > max_columns.min(MAX_RANGES_PER_UNIT);
        columns.truncate(max_columns.min(MAX_RANGES_PER_UNIT));
        columns.sort_unstable();
        let max_rows = cell_limit / columns.len().max(1);
        if rows.len() > max_rows {
            // Preserve the higher-priority samples under the dense allocation limit.
            rows.drain(..rows.len() - max_rows);
            truncated = true;
        }
        rows.sort_by_key(|row| row.number);
        let mut sheet = PreviewSheet {
            priority: if rows.is_empty() {
                0
            } else {
                self.priority + field_priority(&self.name)
            },
            name: self.name,
            truncated,
            columns,
            rows: Vec::new(),
            row_numbers: Vec::new(),
            total_rows: BTreeSet::new(),
            formula_rows: BTreeSet::new(),
        };
        for row in rows {
            let mut values = vec![String::new(); sheet.columns.len()];
            for (col, value) in row.cells {
                if let Ok(index) = sheet.columns.binary_search(&col) {
                    values[index] = value;
                }
            }
            if values.iter().all(String::is_empty) {
                sheet.truncated = true;
                continue;
            }
            if row.total {
                sheet.total_rows.insert(row.number);
            }
            if row.formula {
                sheet.formula_rows.insert(row.number);
            }
            sheet.rows.push(values);
            sheet.row_numbers.push(row.number);
        }
        sheet
    }
}

pub(in crate::office) fn probe_order(names: &[String], max_sheets: usize) -> Vec<usize> {
    let n = names.len();
    let limit = max_sheets.clamp(PROBE_LIMIT, DIRECTORY_LIMIT);
    let mut indexes: Vec<_> = (0..n).collect();
    if n > limit {
        // Reserve half the survey for evenly spaced sheets even when names are uninformative.
        let spread: BTreeSet<_> = (0..limit / 2)
            .map(|i| i * (n - 1) / (limit / 2 - 1))
            .collect();
        indexes.sort_by_key(|i| (!spread.contains(i), Reverse(field_priority(&names[*i])), *i));
        indexes.truncate(limit);
    }
    indexes.sort_by_key(|i| {
        (
            Reverse(field_priority(&names[*i])),
            *i != 0,
            *i != n - 1,
            *i,
        )
    });
    indexes
}

pub(super) fn is_header_row(cells: &[String]) -> bool {
    is_header_row_values(cells.iter().map(String::as_str))
}

fn is_header_row_values<'a>(cells: impl Iterator<Item = &'a str>) -> bool {
    const LABELS: &[&str] = &[
        "姓名",
        "月份",
        "部门",
        "基本工资",
        "应付工资",
        "实发工资",
        "出勤系数",
        "代扣代缴合计",
        "序号",
        "交易日期",
        "交易币种",
        "交易金额",
        "收款方名称",
        "总计",
        "所属公司",
        "送审合同类型",
        "审批流",
        "项目",
        "项目名称",
        "名称",
        "数量",
        "金额",
        "单位",
        "余额",
        "差异",
        "差异金额",
        "异常说明",
        "状态",
        "结果",
        "负责人",
        "预算额",
        "实付额",
        "实收额",
        "实际金额",
        "Name",
        "Amount",
        "Date",
        "Total",
    ];
    let mut labels = 0;
    for cell in cells {
        if cell.parse::<f64>().is_ok() {
            return false;
        }
        let label = cell.split(['(', '（']).next().unwrap_or(cell).trim();
        labels += usize::from(LABELS.contains(&label));
    }
    labels >= 2
}
