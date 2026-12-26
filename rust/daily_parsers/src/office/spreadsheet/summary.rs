use super::model::{numeric, XlsxRow};
use crate::contract::{ContentUnitKind, SourceRange};
use std::collections::HashMap;

#[cfg(test)]
mod tests;

const SUMMARY_CHARS: usize = 480;
const SCOPE: &str = "统计仅指本次读取范围。";

fn identity_label(label: &str) -> bool {
    matches!(label.trim(), "姓名" | "Name")
}

fn update_labels<'a>(labels: &mut Vec<&'a str>, row: &'a XlsxRow) {
    labels.resize(labels.len().max(row.cells.len()), "");
    for (label, cell) in labels.iter_mut().zip(&row.cells) {
        if !cell.is_empty() {
            *label = cell;
        }
    }
}

fn column_field(labels: &[&str], column: usize, value: &str) -> Option<String> {
    let label = labels.get(column).copied().unwrap_or_default();
    // 一个 Unicode 字符最多四字节。超长表头可能被整列共用，先排除绝不可能放下的字段。
    if label.len() + value.len() > 4 * SUMMARY_CHARS {
        return None;
    }
    Some(if label.is_empty() {
        format!("列{} = {value}；", column + 1)
    } else {
        format!("{label} = {value}；")
    })
}

fn derived_row(text: String, ranges: Vec<SourceRange>) -> XlsxRow {
    // Only totals explicitly present in the workbook receive Total priority.
    XlsxRow {
        text,
        kind: ContentUnitKind::TableRow,
        ranges,
        separator: None,
        cells: vec![],
    }
}

pub(super) fn xlsx_unidentified_numeric_rows(rows: &[XlsxRow]) -> Vec<XlsxRow> {
    let mut labels = Vec::new();
    let mut identity = None;
    let mut result = Vec::new();
    for row in rows {
        if row.kind == ContentUnitKind::TableHeader {
            update_labels(&mut labels, row);
            identity = identity.or_else(|| row.cells.iter().position(|cell| identity_label(cell)));
            continue;
        }
        let Some(identity_column) = identity else {
            continue;
        };
        if row.kind != ContentUnitKind::TableRow
            || row
                .cells
                .get(identity_column)
                .is_some_and(|value| !value.is_empty())
            || row
                .cells
                .iter()
                .filter(|value| numeric(value))
                .nth(1)
                .is_none()
        {
            continue;
        }
        let number = row.ranges.first().map_or(0, |range| range.start);
        let prefix = format!("原表数值行（第 {number} 行，未标姓名）：");
        let mut text = prefix.clone();
        for (column, value) in row.cells.iter().enumerate() {
            if !numeric(value) {
                continue;
            }
            let field = column_field(&labels, column, value);
            let length = field
                .as_ref()
                .map_or(SUMMARY_CHARS + 1, |s| s.chars().count());
            if text != prefix && text.chars().count() + length > SUMMARY_CHARS {
                result.push(derived_row(text, row.ranges.clone()));
                text = prefix.clone();
            }
            if let Some(field) = field.filter(|_| text.chars().count() + length <= SUMMARY_CHARS) {
                text.push_str(&field);
            }
        }
        if text != prefix {
            result.push(derived_row(text, row.ranges.clone()));
        }
    }
    result
}

pub(super) fn xlsx_band_rows(rows: &[XlsxRow]) -> Vec<XlsxRow> {
    if !rows.iter().any(|row| {
        row.cells.first().is_some_and(|cell| cell == "所属公司")
            && row.cells.get(1).is_some_and(|cell| cell == "送审合同类型")
    }) {
        return vec![];
    }
    let mut result = Vec::new();
    for pair in rows.windows(2) {
        let bands = &pair[0];
        let data = &pair[1];
        if !bands
            .ranges
            .first()
            .zip(data.ranges.first())
            .is_some_and(|(left, right)| left.end == right.start && left.label == right.label)
        {
            continue;
        }
        if data.cells.len() < 3 || data.cells[0].is_empty() || data.cells[1].is_empty() {
            continue;
        }
        let intervals: Vec<_> = bands
            .cells
            .iter()
            .enumerate()
            .skip(2)
            .filter(|(_, value)| value.trim_start().starts_with("金额 [") && value.contains(')'))
            .map(|(column, value)| (column, value.as_str()))
            .collect();
        if intervals.is_empty() {
            continue;
        }
        let mut text = format!(
            "所属公司 = {}；送审合同类型 = {}；金额档 = {}；仅对应原表这两行。",
            data.cells[0],
            data.cells[1],
            intervals
                .iter()
                .map(|(_, label)| *label)
                .collect::<Vec<_>>()
                .join("、")
        );
        if text.chars().count() > SUMMARY_CHARS {
            continue;
        }
        if let [(column, _)] = intervals.as_slice() {
            if let Some(flow) = data.cells.get(*column).filter(|s| !s.is_empty()) {
                let detail = format!("审批流 = {flow}；");
                if text.chars().count() + detail.chars().count() <= SUMMARY_CHARS {
                    text.push_str(&detail);
                }
            }
        }
        result.push(derived_row(
            text,
            bands.ranges.iter().chain(&data.ranges).cloned().collect(),
        ));
    }
    result
}

pub(super) fn xlsx_window_summaries(rows: &[XlsxRow]) -> Vec<XlsxRow> {
    let header_index = rows
        .iter()
        .rposition(|row| row.kind == ContentUnitKind::TableHeader);
    let Some(header_index) = header_index else {
        return vec![];
    };
    let mut header = Vec::new();
    for row in &rows[..=header_index] {
        if row.kind == ContentUnitKind::TableHeader {
            update_labels(&mut header, row);
        }
    }
    let data: Vec<_> = rows[header_index + 1..]
        .iter()
        .filter(|row| {
            row.kind == ContentUnitKind::TableRow
                && row.cells.iter().filter(|cell| !cell.is_empty()).count() >= 2
        })
        .collect();
    if data.len() < 2 {
        return vec![];
    }
    let mut summaries = Vec::new();
    // A repeated identity defines a bounded group. Its common amounts and dates
    // remain attributable to that identity instead of being mixed across people.
    if let Some(column) = header.iter().position(|label| identity_label(label)) {
        let groups = groups_in_source_order(&data, column);
        if groups.len() > 1 {
            for (_, members) in groups {
                if members.len() >= 2 {
                    summaries.extend(xlsx_amount_series(&header, &members, column));
                    summaries.push(xlsx_rows_summary(&header, &members));
                }
            }
        } else {
            summaries.extend(xlsx_amount_series(&header, &data, column));
        }
    }
    summaries.push(xlsx_rows_summary(&header, &data));
    summaries
}

fn groups_in_source_order<'a>(
    data: &[&'a XlsxRow],
    column: usize,
) -> Vec<(&'a str, Vec<&'a XlsxRow>)> {
    let mut groups: Vec<(&str, Vec<&XlsxRow>)> = Vec::new();
    let mut positions = HashMap::new();
    for &row in data {
        let Some(value) = row.cells.get(column).filter(|value| !value.is_empty()) else {
            continue;
        };
        let i = *positions.entry(value.as_str()).or_insert_with(|| {
            groups.push((value, Vec::new()));
            groups.len() - 1
        });
        groups[i].1.push(row);
    }
    groups
}

fn xlsx_amount_series(header: &[&str], data: &[&XlsxRow], identity_column: usize) -> Vec<XlsxRow> {
    let period_column = header
        .iter()
        .position(|label| matches!(label.trim(), "月份" | "交易日期" | "Date" | "Month"));
    let Some(period_column) = period_column else {
        return vec![];
    };
    let Some(identity) = data[0]
        .cells
        .get(identity_column)
        .filter(|id| !id.is_empty())
    else {
        return vec![];
    };
    if data
        .iter()
        .any(|row| row.cells.get(identity_column) != Some(identity))
    {
        return vec![];
    }
    let mut result = Vec::new();
    for label in [
        "应付工资",
        "实发工资",
        "代扣代缴合计",
        "基本工资",
        "交易金额",
        "Amount",
        "Total",
    ] {
        let Some(column) = header.iter().position(|value| value.trim() == label) else {
            continue;
        };
        let values = groups_in_source_order(data, column);
        if values.len() < 2 {
            continue;
        }
        let prefix = format!("读取窗口统计：{} = {identity}；", header[identity_column]);
        let mut summary = WindowSummary::new(prefix.clone());
        let mut used: Vec<&XlsxRow> = Vec::new();
        for (value, members) in values {
            let periods = members
                .iter()
                .filter_map(|row| row.cells.get(period_column))
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join("、");
            let field = format!(
                "{label} = {value}（对应{} = {periods}）；",
                header[period_column]
            );
            if !summary.append("", &field) {
                if used.is_empty() {
                    continue;
                }
                // 当前段先结束。即使此字段单独也放不下，下一字段仍从新段开始。
                result.push(summary.finish_amount(&mut used));
                used.clear();
                summary = WindowSummary::new(prefix.clone());
                if !summary.append("", &field) {
                    continue;
                }
            }
            used.extend(members);
        }
        if !used.is_empty() {
            result.push(summary.finish_amount(&mut used));
        }
    }
    result
}

fn xlsx_rows_summary(header: &[&str], data: &[&XlsxRow]) -> XlsxRow {
    let mut summary = WindowSummary::new(format!(
        "读取窗口统计：本表头对应的已读数据行 {} 条。",
        data.len()
    ));
    let mut common = Vec::new();
    let mut differing = Vec::new();
    for (column, value) in data[0].cells.iter().enumerate() {
        if data.iter().all(|row| row.cells.get(column) == Some(value)) {
            if value.is_empty() {
                continue;
            }
            common.push((column, value));
        } else {
            differing.push(column);
        }
    }
    if differing.len() == 1 {
        let column = differing[0];
        let values = data
            .iter()
            .filter_map(|row| row.cells.get(column))
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("、");
        if let Some(field) = column_field(header, column, &values) {
            summary.append("逐行 ", &field);
        }
    }
    let mut prefix = "这些行的共同值：";
    for field in common
        .into_iter()
        .filter_map(|(column, value)| column_field(header, column, value))
    {
        if summary.append(prefix, &field) {
            prefix = "";
        }
    }
    summary.finish(data)
}

// 窗口统计必须保留范围说明。只允许整组追加，不能单独留下字段引导词。
struct WindowSummary {
    text: String,
    remaining: usize,
}

impl WindowSummary {
    fn new(text: String) -> Self {
        let remaining = SUMMARY_CHARS.saturating_sub(text.chars().count() + SCOPE.chars().count());
        Self { text, remaining }
    }

    fn append(&mut self, prefix: &str, field: &str) -> bool {
        let chars = prefix.chars().count() + field.chars().count();
        if chars > self.remaining {
            return false;
        }
        self.text.push_str(prefix);
        self.text.push_str(field);
        self.remaining -= chars;
        true
    }

    fn finish_amount(self, used: &mut [&XlsxRow]) -> XlsxRow {
        // 等额分组可能交错，恢复源行顺序后才能合并相邻范围。
        used.sort_by_key(|row| row.ranges.first().map(|range| range.start));
        self.finish(used)
    }

    fn finish(mut self, data: &[&XlsxRow]) -> XlsxRow {
        self.text.push_str(SCOPE);
        derived_row(self.text, summary_ranges(data))
    }
}

fn summary_ranges(data: &[&XlsxRow]) -> Vec<SourceRange> {
    let mut ranges: Vec<SourceRange> = Vec::new();
    for row in data {
        for range in &row.ranges {
            if let Some(prior) = ranges.last_mut().filter(|prior| {
                prior.end == range.start
                    && prior.column_start == range.column_start
                    && prior.column_end == range.column_end
                    && prior.label == range.label
            }) {
                prior.end = range.end;
            } else {
                ranges.push(range.clone());
            }
        }
    }
    ranges
}
