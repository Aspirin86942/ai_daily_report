mod model;
mod render;
mod summary;

use crate::office::common::{escape_markdown_cell, OfficeContent};
pub(super) use model::{
    probe_order, PreviewSheet, SheetSample, XlsxBudget, DIRECTORY_LIMIT, MAX_SAMPLE_CELLS,
};
use render::render_workbook;
use std::cmp::Reverse;

pub(super) fn render_selection(
    names: &[String],
    mut sheets: Vec<(usize, PreviewSheet)>,
    budget: &XlsxBudget,
    format: &str,
    mut truncated: bool,
) -> OfficeContent {
    truncated |= sheets.len() < names.len() || sheets.len() > budget.max_sheets;
    // For equal evidence keep the first sheet, then the last, then workbook order.
    sheets.sort_by_key(|(i, s)| {
        (
            Reverse(s.priority),
            *i != 0,
            budget.max_sheets > 1 && *i + 1 != names.len(),
            *i,
        )
    });
    sheets.truncate(budget.max_sheets);
    sheets.sort_by_key(|(i, _)| *i);
    let sheets: Vec<_> = sheets.into_iter().map(|(_, s)| s).collect();
    truncated |= sheets.iter().any(|s| s.truncated);
    let mut directory = String::new();
    if names.len() > 1 {
        directory.push_str("工作表目录");
        let cap = (budget.max_chars / 8).min(2048);
        for (index, name) in names.iter().enumerate() {
            let entry = format!("  [{}] {}", index + 1, escape_markdown_cell(name.clone()));
            if directory.chars().count() + entry.chars().count() > cap {
                directory.push('…');
                break;
            }
            directory.push_str(&entry);
        }
    }
    let (text, audit, limited) = render_workbook(sheets, budget, format, &directory);
    (text, audit, limited || truncated)
}
