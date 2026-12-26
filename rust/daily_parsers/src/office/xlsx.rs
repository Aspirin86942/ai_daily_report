mod xml;

use crate::office::common::OfficeContent;
use crate::office::parts::IndexedParts;
use crate::office::spreadsheet::{
    probe_order, render_selection, SheetSample, XlsxBudget, DIRECTORY_LIMIT, MAX_SAMPLE_CELLS,
};
use crate::settings::{MAX_SHEET_COLUMNS, MAX_SHEET_ROWS};
use std::io::{Read, Seek};
use std::time::Instant;
use xml::{
    parse_workbook_relationships, parse_workbook_sheets, read_string_table, vertical_sum_formula,
    visit_sheet_rows,
};

const PART_LIMIT: usize = 8 * 1024 * 1024;

pub(super) fn parse<R: Read + Seek>(
    mut parts: IndexedParts<'_, R>,
    budget: &XlsxBudget,
) -> Result<OfficeContent, String> {
    if parts.contains("[Content_Types].xml") {
        let types = parts
            .complete("[Content_Types].xml", PART_LIMIT)
            .ok_or("incomplete workbook content types")?;
        let decoded = office_oxide::core::xml::ensure_utf8(&types);
        let xml = decoded.as_deref().unwrap_or(&types);
        super::parts::validate_xml(xml, parts.budget.deadline, &mut 160_000)?;
        super::ooxml::validate_main_type(
            xml,
            "xl/workbook.xml",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml",
        )?;
    }
    parts.budget.reserve_render_time();
    let deadline = parts.budget.deadline;
    let (book, book_partial) = parts.read("xl/workbook.xml", 2 * 1024 * 1024)?;
    let (rels, rels_partial) = parts.read("xl/_rels/workbook.xml.rels", 2 * 1024 * 1024)?;
    if book_partial || rels_partial {
        return Ok(render_selection(&[], vec![], budget, "xlsx", true));
    }
    let (refs, mut truncated) = parse_workbook_sheets(
        std::str::from_utf8(&book).map_err(|e| e.to_string())?,
        DIRECTORY_LIMIT,
        deadline,
    )?;
    let relationships = parse_workbook_relationships(
        std::str::from_utf8(&rels).map_err(|e| e.to_string())?,
        deadline,
    )?;
    let paths = xml::sheet_paths(&refs, &relationships);
    let names: Vec<_> = refs.iter().map(|s| s.name.clone()).collect();
    let (strings, strings_partial) = if parts.contains("xl/sharedStrings.xml") {
        let (xml, partial) = parts.read("xl/sharedStrings.xml", PART_LIMIT)?;
        read_string_table(
            xml.as_slice(),
            131_072,
            Some(deadline),
            partial.then_some(xml.len() as u64),
        )?
    } else {
        (Vec::new(), false)
    };
    truncated |= strings_partial;
    let mut invalid_index = false;
    let mut has_values = false;
    let mut samples = Vec::new();
    let order = probe_order(&names, budget.max_sheets);
    let count = order.len();
    let mut remaining_values = 16 * 1024 * 1024;
    for (probed, index) in order.into_iter().enumerate() {
        if Instant::now() >= deadline || parts.budget.remaining == 0 {
            truncated = true;
            break;
        }
        let sheet = &refs[index];
        let Some(path) = paths[index] else {
            truncated = true;
            continue;
        };
        let allowance = PART_LIMIT.min(parts.budget.remaining / (count - probed));
        let (xml, partial) = parts.read(path, allowance)?;
        let mut sample = SheetSample::new(&sheet.name, budget.max_rows);
        let mut value_bytes = PART_LIMIT.min(remaining_values / (count - probed));
        let value_allowance = value_bytes;
        let limited = visit_sheet_rows(
            xml.as_slice(),
            MAX_SHEET_ROWS as usize,
            MAX_SHEET_COLUMNS as usize,
            Some(deadline),
            partial.then_some(xml.len() as u64),
            |n, row| {
                if row.is_empty() {
                    sample.gap(n);
                    return Ok(true);
                }
                let mut values = Vec::with_capacity(row.len());
                let mut row_bytes = 0;
                let mut formula = false;
                let mut sum = false;
                for cell in row {
                    if !cell.formula.is_empty() {
                        formula = true;
                        sum |= vertical_sum_formula(&cell.formula, n);
                    }
                    let mut value = cell.text.trim();
                    if cell.shared && !value.is_empty() {
                        let id = value.parse::<usize>().ok();
                        let Some(Some(shared)) = id.and_then(|i| strings.get(i)) else {
                            invalid_index |= id.is_none() || !strings_partial;
                            sample.gap(n);
                            return Ok(true);
                        };
                        value = shared;
                    }
                    if !value.is_empty() {
                        row_bytes += value.len() + size_of::<(usize, String)>();
                        if row_bytes > 2 * 1024 * 1024 {
                            sample.gap(n);
                            return Ok(true);
                        }
                        if row_bytes > value_bytes {
                            return Ok(false);
                        }
                        values.push((cell.column, value));
                    }
                }
                value_bytes -= row_bytes;
                has_values |= !values.is_empty();
                sample.observe(n, values, formula, sum);
                Ok(true)
            },
        )?;
        remaining_values -= value_allowance - value_bytes;
        sample.truncated |= limited;
        samples.push((
            index,
            sample.finish(budget.max_columns, MAX_SAMPLE_CELLS / count),
        ));
    }
    if invalid_index && !has_values {
        return Err("invalid shared string index".into());
    }
    Ok(render_selection(&names, samples, budget, "xlsx", truncated))
}
