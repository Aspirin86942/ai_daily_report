use crate::contract::{
    column_label, ContentUnitKind, SourceRange, SourceRangeUnit, CHINESE_TOTAL_LABELS,
    MAX_CONTENT_UNITS, MAX_RANGES_PER_UNIT, MAX_RANGE_LABEL_CHARS,
};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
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
    pub(super) rows: Vec<SampleRow<String>>,
    pub(super) columns: Vec<usize>,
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

fn sheet_range(label: Option<String>, row: u64, column: u64) -> SourceRange {
    let mut range = SourceRange::new(SourceRangeUnit::SheetRow, row, row + 1, label);
    range.column_start = Some(column);
    range.column_end = Some(column + 1);
    range
}

pub(super) fn render_row(
    name: &str,
    row: u64,
    columns: &[usize],
    positioned: &[(usize, String)],
    metadata: bool,
    cells: &mut [String],
) -> (String, Vec<SourceRange>) {
    use crate::office::common::escape_markdown_cell;
    use std::fmt::Write;

    let mut line = String::new();
    let mut result: Vec<SourceRange> = Vec::new();
    for (i, cell) in cells.iter_mut().enumerate() {
        if cell.is_empty() {
            continue;
        }
        *cell = escape_markdown_cell(std::mem::take(cell));
        if cell.is_empty() {
            continue;
        }
        if !line.is_empty() {
            line.push_str(" | ");
        }
        if let Some((_, letter)) = positioned.get(i) {
            write!(line, "{letter}{row}={cell}").unwrap();
        } else if metadata {
            line.push_str(cell);
        }
        let start = columns[i] as u64;
        if let Some(last) = result.last_mut().filter(|r| r.column_end == Some(start)) {
            last.column_end = Some(start + 1);
        } else {
            result.push(sheet_range(Some(name.to_owned()), row, start));
        }
    }
    if positioned.is_empty() && !metadata {
        line = format!("| {} |", cells.join(" | "));
    }
    (line, result)
}

#[derive(Clone, Copy)]
pub(super) struct CellRef<'a> {
    row: u64,
    column: &'a (usize, String),
    pub text: &'a str,
    chars: usize,
}

impl<'a> CellRef<'a> {
    pub fn new(row: &'a XlsxRow, columns: &'a [(usize, String)], i: usize) -> Option<Self> {
        let text = row.cells[i].as_str();
        (!text.is_empty()).then(|| Self {
            row: row.ranges[0].start,
            column: &columns[i],
            text,
            chars: text.chars().count(),
        })
    }

    fn address_chars(self) -> usize {
        self.column.1.len() + self.row.ilog10() as usize + 1
    }
}

pub(super) struct Field<'a> {
    pub value: CellRef<'a>,
    pub header: Option<CellRef<'a>>,
    pub key: Option<CellRef<'a>>,
    pub exception_detail: bool,
    pub unit: Option<CellRef<'a>>,
}

impl Field<'_> {
    pub fn chars(&self) -> usize {
        self.value.address_chars()
            + self.value.chars
            + " = \n".len()
            + self.header.map_or(0, |h| h.chars + 1)
            + self.key.map_or(0, |k| k.address_chars() + k.chars + 3)
            + self.unit.map_or(0, |u| u.chars + 2)
    }

    pub fn render(&self, label: &Option<String>) -> (String, Vec<SourceRange>) {
        use std::fmt::Write;
        let v = self.value;
        let mut text = format!("{}{}", v.column.1, v.row);
        if let Some(h) = self.header {
            write!(text, " {}", h.text).unwrap();
        }
        write!(text, " = {}", v.text).unwrap();
        if let Some(k) = self.key {
            write!(text, "（{}{} {}）", k.column.1, k.row, k.text).unwrap();
        }
        if let Some(u) = self.unit {
            write!(text, "（{}）", u.text).unwrap();
        }
        debug_assert_eq!(text.chars().count() + 1, self.chars());
        let ranges = [Some(v), self.header, self.key, self.unit]
            .into_iter()
            .flatten()
            .map(|cell| sheet_range(label.clone(), cell.row, cell.column.0 as u64))
            .collect();
        (text, ranges)
    }
}

fn may_contain_label(value: &str) -> bool {
    value
        .bytes()
        .any(|c| c.is_ascii_alphabetic() || !c.is_ascii())
}

pub(super) fn exception(value: &str) -> bool {
    if !may_contain_label(value) {
        return false;
    }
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
        || (value.bytes().any(|c| c.is_ascii_alphabetic()) && {
            let lower = value.to_ascii_lowercase();
            ["exception", "overdue", "variance", "failed"]
                .iter()
                .any(|word| lower.contains(word))
        })
}

fn unit_scope(value: &str) -> Option<&str> {
    let value = value.trim();
    if let Some(note) = value.strip_prefix("Unit:") {
        return (!note.trim().is_empty()).then_some("");
    }
    let (scope, tail) = value.split_once("单位")?;
    if matches!(scope.trim(), "收款" | "付款") {
        return None;
    }
    let note = tail
        .strip_prefix(['：', ':'])
        .or_else(|| tail.strip_prefix(' '))?;
    (!note.trim().is_empty()).then_some(scope.trim())
}

fn unit(value: &str) -> bool {
    unit_scope(value).is_some()
}

pub(super) fn numeric(value: &str) -> bool {
    let value = value.strip_suffix('元').map_or(value, |s| {
        s.strip_suffix(['万', '亿']).unwrap_or(s).trim_end()
    });
    let value = value.strip_prefix(['¥', '￥']).unwrap_or(value);
    if value.parse::<f64>().is_ok() {
        return true;
    }
    let unsigned = value.strip_prefix(['-', '+']).unwrap_or(value);
    let Some((first, rest)) = unsigned.split_once(',') else {
        return false;
    };
    let (groups, fraction) = rest.split_once('.').unwrap_or((rest, ""));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    (1..=3).contains(&first.len())
        && digits(first)
        && digits(fraction)
        && groups.split(',').all(|s| s.len() == 3 && digits(s))
}

pub(super) fn amount_header(title: &str) -> bool {
    let name = column_label(title);
    name.ends_with("金额")
        || matches!(name, "实付" | "实收" | "预算")
        || name.eq_ignore_ascii_case("Amount")
        || ["预算额", "实付额", "实收额", "单价", "总价", "价款", "余额"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

// A sheet-wide note can qualify a matching field. A column with its own unit is already explicit.
pub(super) fn unit_columns<'a>(
    header: &'a XlsxRow,
    units: &'a XlsxRow,
    columns: &'a [(usize, String)],
) -> Vec<Option<CellRef<'a>>> {
    let matches =
        |name: &str, scope: &str| name.ends_with(scope) || (scope == "金额" && amount_header(name));
    let mut aligned = vec![None; columns.len()];
    let mut scoped = Vec::new();
    let mut count = 0;
    for (i, text) in units.cells.iter().enumerate() {
        let Some(scope) = unit_scope(text) else {
            continue;
        };
        count += 1;
        let note = CellRef::new(units, columns, i);
        if scope.is_empty() {
            aligned[i] = note;
        } else {
            if matches(header.cells[i].trim(), scope) {
                aligned[i] = note;
            }
            scoped.push((scope, note));
        }
    }
    if count < 2 && scoped.is_empty() {
        aligned.fill(None);
        return aligned;
    }
    for (label, note) in header.cells.iter().zip(&mut aligned) {
        let name = label.trim();
        if name.is_empty() || name.contains(['(', '（', '[', '【', '/', '%', '％']) {
            *note = None;
        } else if note.is_none() {
            let mut applicable = scoped.iter().filter(|(scope, _)| matches(name, scope));
            let first = applicable.next();
            if applicable.next().is_none() {
                *note = first.and_then(|(_, cell)| *cell);
            }
        }
    }
    aligned
}

pub(super) fn total(value: &str) -> bool {
    CHINESE_TOTAL_LABELS.iter().any(|word| value.contains(word))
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

#[derive(Debug)]
pub(super) struct SampleRow<T> {
    pub number: u64,
    pub cells: Vec<T>,
    pub formula: bool,
    pub kind: ContentUnitKind,
    pub gap_before: bool,
}

type SourceRow = SampleRow<(usize, String)>;
const STRUCTURE: u8 = 5;

// A header cannot evict an observed exception until a better fact needs it.
pub(in crate::office) struct SheetSample {
    name: String,
    limit: usize,
    rows: BTreeMap<(u8, u64), SourceRow>,
    pending: VecDeque<SourceRow>,
    blocked_by: Option<(u8, u64)>,
    possible_header: Option<SourceRow>,
    gaps: Vec<u64>,
    last_fact: Option<u64>,
    priority: u8,
    pub truncated: bool,
}

impl SheetSample {
    pub fn new(name: &str, limit: usize) -> Self {
        Self {
            name: name.chars().take(MAX_RANGE_LABEL_CHARS).collect(),
            limit: limit.min(MAX_CONTENT_UNITS),
            rows: BTreeMap::new(),
            pending: VecDeque::new(),
            blocked_by: None,
            possible_header: None,
            gaps: Vec::new(),
            last_fact: None,
            priority: 0,
            truncated: false,
        }
    }

    fn row_key(priority: u8, number: u64) -> (u8, u64) {
        (
            priority,
            if priority == 1 {
                u64::MAX - number
            } else {
                number
            },
        )
    }

    pub fn gap(&mut self, number: u64) {
        self.resolve_header(|_| false);
        self.blocked_by = None;
        self.pending.retain(|row| row.number != number);
        for priority in [1, 3, 4, STRUCTURE] {
            if self.rows.remove(&Self::row_key(priority, number)).is_some() {
                break;
            }
        }
        self.truncated = true;
        self.gaps.push(number);
    }

    pub fn observe<T: AsRef<str> + Into<String>>(
        &mut self,
        number: u64,
        cells: Vec<(usize, T)>,
        formula: bool,
        sum: bool,
    ) {
        if cells.is_empty() || self.limit == 0 {
            return;
        }
        self.resolve_header(|col| {
            cells
                .iter()
                .any(|(i, v)| *i == col && numeric(v.as_ref().trim()))
        });
        let values = || cells.iter().map(|(_, v)| v.as_ref().trim());
        let kind = if sum {
            ContentUnitKind::Total
        } else if values().all(unit) {
            ContentUnitKind::Unit
        } else if cells.len() >= 2 && is_header_row_values(values()) {
            ContentUnitKind::TableHeader
        } else if values().any(total) {
            ContentUnitKind::Total
        } else {
            ContentUnitKind::TableRow
        };
        let special = kind.is_usable() && values().any(exception);
        let confirm =
            kind == ContentUnitKind::TableRow && !formula && !special && possible_header(&cells);
        let row = || SampleRow {
            number,
            cells: cells.into_iter().map(|(col, v)| (col, v.into())).collect(),
            formula,
            kind,
            gap_before: false,
        };
        if confirm {
            self.possible_header = Some(row());
        } else {
            self.keep(number, kind, special, row);
        }
    }

    fn resolve_header(&mut self, numeric_at: impl FnOnce(usize) -> bool) {
        if let Some(mut row) = self.possible_header.take() {
            if row.cells.last().is_some_and(|(col, _)| numeric_at(*col)) {
                row.kind = ContentUnitKind::TableHeader;
            }
            self.keep(row.number, row.kind, false, || row);
        }
    }

    fn keep(
        &mut self,
        number: u64,
        kind: ContentUnitKind,
        special: bool,
        row: impl FnOnce() -> SourceRow,
    ) {
        if !kind.is_usable() {
            self.blocked_by = None;
            // Only consecutive headers and notes share a scope. Remember the break
            // even if sampling later discards every intervening detail row.
            if let Some(previous) = self.last_fact.take() {
                self.pending.clear();
                self.gaps.push(previous);
            }
            self.pending.push_back(row());
            if self.pending.len() >= self.limit {
                self.truncated = true;
                self.gaps.push(self.pending.pop_front().unwrap().number);
            }
            return;
        }
        self.last_fact = Some(number);
        let priority = if special {
            4
        } else if kind == ContentUnitKind::Total {
            3
        } else {
            1
        };
        self.priority = self.priority.max(if priority > 1 {
            4
        } else if self.pending.is_empty() {
            1
        } else {
            2
        });
        let key = Self::row_key(priority, number);
        // 候选池和待配表头未变时，上次阻止替换的行仍在淘汰范围内。
        if self.blocked_by.is_some_and(|blocked| blocked >= key) {
            return;
        }
        let excess = (self.rows.len() + self.pending.len() + 1).saturating_sub(self.limit);
        self.truncated |= excess != 0;
        self.blocked_by = self
            .rows
            .keys()
            .take(excess)
            .copied()
            .find(|k| k.0 != STRUCTURE && *k >= key);
        if self.blocked_by.is_some() {
            return;
        }
        for _ in 0..excess {
            let (_, old) = self.rows.pop_first().unwrap();
            if !old.kind.is_usable() {
                self.gaps.push(old.number);
            }
        }
        for note in self.pending.drain(..) {
            self.rows
                .insert(Self::row_key(STRUCTURE, note.number), note);
        }
        self.rows.insert(key, row());
    }

    pub fn finish(mut self, max_columns: usize, cell_limit: usize) -> PreviewSheet {
        self.resolve_header(|_| false);
        let spare = self.limit - self.rows.len();
        self.truncated |= self.pending.len() > spare;
        for note in self.pending.into_iter().take(spare) {
            self.rows
                .insert(Self::row_key(STRUCTURE, note.number), note);
        }
        let mut rows: Vec<_> = self.rows.into_values().collect();
        let limit = max_columns.min(MAX_RANGES_PER_UNIT);
        let mut columns: Vec<_> = rows
            .iter()
            .flat_map(|row| row.cells.iter().map(|c| c.0))
            .collect();
        columns.sort_unstable();
        columns.dedup();
        let mut truncated = self.truncated || columns.len() > limit;
        if columns.len() > limit {
            let mut scores = vec![0; columns.last().unwrap() + 1];
            for (col, value) in rows.iter().flat_map(|row| &row.cells) {
                if scores[*col] < 4 && may_contain_label(value) {
                    scores[*col] = scores[*col].max(field_priority(value));
                }
            }
            columns[1..].sort_by_key(|&c| (Reverse(scores[c]), c));
            columns.truncate(limit);
            columns.sort_unstable();
        }
        let max_rows = cell_limit / columns.len().max(1);
        if rows.len() > max_rows {
            // Preserve the higher-priority samples under the dense allocation limit.
            for row in rows.drain(..rows.len() - max_rows) {
                if !row.kind.is_usable() {
                    self.gaps.push(row.number);
                }
            }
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
            rows: Vec::with_capacity(rows.len()),
        };
        self.gaps.sort_unstable();
        let mut gaps = self.gaps.into_iter().peekable();
        let mut gap_before = false;
        for row in rows {
            let mut values = vec![String::new(); sheet.columns.len()];
            for (col, value) in row.cells {
                if let Ok(index) = sheet.columns.binary_search(&col) {
                    values[index] = value;
                }
            }
            if values.iter().all(String::is_empty) {
                sheet.truncated = true;
                gap_before |= !row.kind.is_usable();
                continue;
            }
            while gaps.next_if(|&n| n < row.number).is_some() {
                gap_before = true;
            }
            sheet.rows.push(SampleRow {
                number: row.number,
                cells: values,
                formula: row.formula,
                kind: row.kind,
                gap_before: std::mem::take(&mut gap_before),
            });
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
        indexes
            .sort_by_cached_key(|i| (!spread.contains(i), Reverse(field_priority(&names[*i])), *i));
        indexes.truncate(limit);
    }
    indexes.sort_by_cached_key(|i| {
        (
            Reverse(field_priority(&names[*i])),
            *i != 0,
            *i != n - 1,
            *i,
        )
    });
    indexes
}

#[cfg(test)]
pub(super) fn is_header_row(cells: &[String]) -> bool {
    is_header_row_values(cells.iter().map(String::as_str))
}

fn possible_header<T: AsRef<str>>(cells: &[(usize, T)]) -> bool {
    const KEYS: &[&str] = &[
        "项目",
        "项目名称",
        "商品",
        "产品",
        "客户",
        "规格",
        "科目",
        "摘要",
        "名称",
        "部门",
        "姓名",
    ];
    let title = match cells {
        [(col, value)] if *col > 1 => value,
        [(_, key), (_, value)] if KEYS.contains(&key.as_ref().trim()) => value,
        _ => return false,
    };
    column_label(title.as_ref()) == "数量" || amount_header(title.as_ref())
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
        "摘要",
        "收款单位",
        "付款单位",
        "收款方名称",
        "总计",
        "所属公司",
        "送审合同类型",
        "审批流",
        "项目",
        "项目名称",
        "名称",
        "数量",
        "单位",
        "余额",
        "差异",
        "异常说明",
        "状态",
        "结果",
        "负责人",
        "预算额",
        "实付额",
        "实收额",
        "Name",
        "Amount",
        "Date",
        "Total",
    ];
    let mut labels = 0;
    for cell in cells {
        if cell.is_empty() {
            continue;
        }
        if numeric(cell) {
            return false;
        }
        let label = column_label(cell);
        labels += usize::from(LABELS.contains(&label) || label.ends_with("金额"));
    }
    labels >= 2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spreadsheet_totals_allow_chinese_infixes_but_only_exact_english_total() {
        for word in ["合计", "小计", "总计", "总额"] {
            assert!(total(&format!("本期{word}说明")));
        }
        assert!(total(" tOTal "));
        for label in ["subtotal", "Grand Total", "total:", ""] {
            assert!(!total(label));
        }
        for label in [" 金额 (元) ", "实际金额（万元）", " Amount(USD)"] {
            assert!(amount_header(label));
        }
        assert!(!amount_header("（金额）"));
    }

    #[test]
    fn discarding_a_pending_note_reopens_the_sample_for_a_total() {
        let mut sheet = SheetSample::new("金额", 2);
        for (number, value) in [(1, "12"), (2, "异常"), (3, "单位：元"), (4, "合计")] {
            sheet.observe(number, vec![(1, value)], false, false);
        }
        assert!(!sheet.rows.contains_key(&(3, 4)));
        sheet.gap(3);
        sheet.observe(5, vec![(1, "合计")], false, false);
        assert!(sheet.rows.contains_key(&(3, 5)));
        assert!(sheet.rows.contains_key(&(4, 2)));
    }

    #[test]
    fn sheet_sampling_rejection_keeps_room_for_later_exceptions() {
        let n = if cfg!(debug_assertions) { 64 } else { 5_000 };
        let mut sheet = SheetSample::new("业务", 2 * n);
        for (group, value) in ["12", "异常", "单位：元"].iter().enumerate() {
            for i in 1..=n {
                sheet.observe((group * n + i) as u64, vec![(1, *value)], false, false);
            }
        }
        assert_eq!(sheet.pending.len(), n);
        let started = Instant::now();
        for i in 1..=n {
            sheet.observe((3 * n + i) as u64, vec![(1, "合计")], false, false);
        }
        eprintln!("rejected totals: {n}, elapsed: {:?}", started.elapsed());
        assert_eq!(sheet.pending.len(), n);
        assert_eq!(sheet.rows.len(), 2 * n);
        sheet.observe((4 * n + 1) as u64, vec![(1, "逾期")], false, false);
        assert!(sheet.pending.is_empty());
        assert!(!sheet.rows.contains_key(&(4, (n + 1) as u64)));
        assert!(sheet.rows.contains_key(&(4, (4 * n + 1) as u64)));
    }
}
