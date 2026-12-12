use super::model::{
    column_name, exception, is_header_row, render_row, total, unit, unit_columns, CellRef, Field,
    PreviewSheet, XlsxBudget, XlsxRow,
};
use super::summary::{xlsx_band_rows, xlsx_unidentified_numeric_rows, xlsx_window_summaries};
use crate::contract::{AuditTextBuilder, ContentUnitKind, MAX_CONTENT_UNITS, MAX_RANGES_PER_UNIT};
use crate::office::common::{escape_markdown_cell, OfficeContent};
use std::time::Instant;

struct Candidate<'a> {
    source: &'a XlsxRow,
    field: Option<Field<'a>>,
    cost: usize,
    required: usize,
    prefix_slots: usize,
    selected: bool,
}

impl Candidate<'_> {
    fn raw(&self) -> bool {
        !self.source.cells.is_empty() && self.source.kind != ContentUnitKind::Placeholder
    }

    fn structural(&self) -> bool {
        matches!(
            self.source.kind,
            ContentUnitKind::TableHeader | ContentUnitKind::Unit | ContentUnitKind::Heading
        )
    }

    fn included(&self, covered: usize) -> bool {
        self.selected || (self.structural() && self.required <= covered)
    }

    fn priority(&self) -> usize {
        let signal = match &self.field {
            Some(f) if exception(f.value.text) => 0,
            Some(f) if f.key_exception => 1,
            None if self.source.cells.iter().any(|cell| exception(cell)) => 0,
            None if self.source.kind == ContentUnitKind::Total
                && self.source.cells.iter().all(|v| {
                    matches!(v.as_str(), "" | "合计" | "总计" | "小计" | "总额")
                        || v.eq_ignore_ascii_case("total")
                }) =>
            {
                return 5
            }
            _ => 2,
        };
        3 * usize::from(self.source.kind != ContentUnitKind::Total) + signal
    }
}

fn visit_fields<'a>(
    rows: impl Iterator<Item = &'a XlsxRow>,
    columns: &'a [(usize, String)],
    mut push: impl FnMut(&'a XlsxRow, Option<Field<'a>>),
) {
    let mut header = None;
    let mut units = None;
    let mut data_since_unit = false;
    let mut labels = None;
    for row in rows {
        if columns.is_empty() {
            push(row, None);
            continue;
        }
        match row.kind {
            ContentUnitKind::TableHeader => {
                if data_since_unit {
                    units = None;
                }
                header = Some(row);
                labels = None;
            }
            ContentUnitKind::Unit => {
                units = Some(row);
                data_since_unit = false;
                labels = None;
            }
            ContentUnitKind::TableRow | ContentUnitKind::Total => data_since_unit = true,
            _ => {}
        }
        let split = row.kind == ContentUnitKind::Total
            || (row.kind == ContentUnitKind::TableRow && row.cells.iter().any(|s| exception(s)));
        if !split {
            push(row, None);
            continue;
        }
        let first = CellRef::new(row, columns, 0);
        let key_exception = first.is_some_and(|v| exception(v.text));
        let key = first.filter(|v| {
            total(v.text) || key_exception || (columns[0].0 == 1 && v.text.parse::<f64>().is_err())
        });
        let start = usize::from(key.is_some());
        if row.cells[start..].iter().all(String::is_empty) {
            push(row, None);
            continue;
        }
        let (names, notes) = labels.get_or_insert_with(|| {
            let names: Vec<_> = (0..columns.len())
                .map(|i| header.and_then(|h| CellRef::new(h, columns, i)))
                .collect();
            let notes = header
                .zip(units)
                .map(|(h, u)| unit_columns(h, u, columns))
                .unwrap_or_default();
            (names, notes)
        });
        for (i, &name) in names.iter().enumerate().skip(start) {
            if let Some(value) = CellRef::new(row, columns, i) {
                let field = Field {
                    value,
                    key,
                    key_exception,
                    header: name,
                    unit: notes.get(i).copied().flatten(),
                };
                push(row, Some(field));
            }
        }
    }
}

struct SheetSelection<'a> {
    heading: &'a str,
    rows: Vec<Candidate<'a>>,
    covered: usize,
    covered_slots: usize,
    raw_cost: usize,
    raw_slots: usize,
}

impl<'a> SheetSelection<'a> {
    fn new(
        heading: &'a str,
        input: impl Iterator<Item = &'a XlsxRow>,
        columns: &'a [(usize, String)],
    ) -> Self {
        let mut rows = Vec::with_capacity(input.size_hint().1.unwrap_or_default());
        let mut required = heading.chars().count() + 1;
        let mut raw_cost = required;
        let (mut prefix_slots, mut raw_slots) = (1, 1);
        visit_fields(input, columns, |source, field| {
            let cost = field.as_ref().map_or_else(|| source.chars(), Field::chars);
            let slots = 1 + usize::from(source.separator.is_some());
            let mut row = Candidate {
                source,
                field,
                cost,
                required,
                prefix_slots,
                selected: false,
            };
            if row.structural() {
                required += row.cost;
                prefix_slots += slots;
                row.required = required;
                row.prefix_slots = prefix_slots;
            }
            if row.raw() {
                raw_cost += row.cost;
                raw_slots += slots;
            }
            rows.push(row);
        });
        Self {
            heading,
            rows,
            covered: 0,
            covered_slots: 0,
            raw_cost,
            raw_slots,
        }
    }

    fn admit(&mut self, index: usize, remaining: &mut usize, slots: &mut usize) {
        let row = &mut self.rows[index];
        let cost = row.cost + row.required.saturating_sub(self.covered);
        let needed = 1 + row.prefix_slots.saturating_sub(self.covered_slots);
        if cost <= *remaining && needed <= *slots {
            self.covered = self.covered.max(row.required);
            self.covered_slots = self.covered_slots.max(row.prefix_slots);
            row.selected = true;
            *remaining -= cost;
            *slots -= needed;
        }
    }
}

pub(super) fn render_workbook(
    sheets: Vec<PreviewSheet>,
    budget: &XlsxBudget,
    format: &str,
    directory: &str,
) -> OfficeContent {
    let mut builder = AuditTextBuilder::new(budget.max_chars as u64, format);
    let mut title = format!("# {} preview", format.to_ascii_uppercase());
    if !directory.is_empty() {
        title.push('\n');
        title.push_str(directory);
    }
    builder.push(&title, ContentUnitKind::Heading, vec![]);
    let wall_remaining = budget.deadline.saturating_duration_since(Instant::now());
    let select_until =
        budget.deadline - (wall_remaining / 4).min(std::time::Duration::from_millis(200));
    let prepare_until =
        select_until - (wall_remaining / 8).min(std::time::Duration::from_millis(100));
    let mut limited = false;
    let prepared = prepare_sheets(sheets, &mut builder, prepare_until, &mut limited);
    let remaining = budget.max_chars.saturating_sub(title.chars().count());
    let choices = select_rows(&prepared, remaining, select_until, &mut limited);
    write_selected(&mut builder, choices, budget.deadline, &mut limited);
    let (content, audit, truncated) = builder.finish();
    (content, audit, truncated || limited)
}

type PreparedSheet = (String, Vec<XlsxRow>, Vec<(usize, String)>);

fn prepare_sheets(
    sheets: Vec<PreviewSheet>,
    builder: &mut AuditTextBuilder,
    prepare_until: Instant,
    truncated: &mut bool,
) -> Vec<PreparedSheet> {
    let mut prepared = Vec::new();
    for mut sheet in sheets {
        if sheet.rows.is_empty() {
            *truncated |= Instant::now() >= prepare_until;
        }
        for rows in sheet.rows.chunk_by_mut(|_, next| !next.gap_before) {
            if Instant::now() >= prepare_until {
                *truncated = true;
                return prepared;
            }
            let first_part = !rows[0].gap_before;
            let heading = format!("## Sheet: {}", escape_markdown_cell(sheet.name.clone()));
            let col_count = sheet.columns.len();
            let positioned = sheet.columns.last().is_some_and(|col| *col > 12)
                || !sheet.columns.iter().copied().eq(1..=col_count);
            let header_index = rows.iter().position(|row| is_header_row(&row.cells));
            let implicit_header = (first_part && rows.len() > 1)
                .then(|| usize::from(rows[0].cells.iter().any(|cell| unit(cell))));
            let labels = &rows[header_index.unwrap_or(0)].cells;
            let identity_columns: Vec<_> = labels
                .iter()
                .enumerate()
                .filter_map(|(index, label)| {
                    matches!(label.trim(), "姓名" | "月份" | "Name" | "Date").then_some(index)
                })
                .collect();
            let mut rendered: Vec<XlsxRow> = Vec::new();
            let columns = if positioned {
                sheet
                    .columns
                    .iter()
                    .map(|&i| (i, column_name(i)))
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            for (index, row) in rows.iter_mut().enumerate() {
                if Instant::now() >= prepare_until {
                    *truncated = true;
                    break;
                }
                let mut cells = std::mem::take(&mut row.cells);
                let metadata = first_part && header_index.is_some_and(|header| index < header);
                let (line, ranges) = render_row(
                    &sheet.name,
                    row.number,
                    &sheet.columns,
                    &columns,
                    metadata,
                    &mut cells,
                );
                for range in &ranges {
                    builder.read(range.clone());
                }
                let unit_line = cells.iter().any(|c| unit(c));
                let formula_padding = row.formula
                    && !identity_columns.is_empty()
                    && identity_columns.iter().all(|column| {
                        cells
                            .get(*column)
                            .is_none_or(|value| value.is_empty() || value == "0")
                    })
                    && cells
                        .iter()
                        .filter(|value| !value.is_empty())
                        .all(|value| value.parse::<f64>().is_ok_and(|number| number == 0.0));
                let kind = if formula_padding {
                    ContentUnitKind::Placeholder
                } else if unit_line {
                    ContentUnitKind::Unit
                } else if is_header_row(&cells) || metadata || implicit_header == Some(index) {
                    ContentUnitKind::TableHeader
                } else if row.total || cells.iter().any(|c| total(c)) {
                    ContentUnitKind::Total
                } else {
                    ContentUnitKind::TableRow
                };
                rendered.push(XlsxRow {
                    text: line,
                    kind,
                    ranges,
                    cells,
                    separator: (kind == ContentUnitKind::TableHeader && !metadata && !positioned)
                        .then(|| format!("| {} |", vec!["---"; col_count].join(" | "))),
                });
            }
            if positioned {
                prepared.push((heading, rendered, columns));
                continue;
            }
            let mut summaries = xlsx_window_summaries(&rendered);
            let whole = summaries.pop();
            let mut projected = xlsx_unidentified_numeric_rows(&rendered);
            projected.extend(xlsx_band_rows(&rendered));
            projected.append(&mut summaries);
            let insert_at = rendered
                .iter()
                .rposition(|row| row.kind == ContentUnitKind::TableHeader)
                .map_or(0, |index| index + 1);
            rendered.splice(insert_at..insert_at, projected);
            if let Some(whole) = whole {
                rendered.push(whole);
            }
            rendered.retain(|row| row.ranges.len() <= MAX_RANGES_PER_UNIT);
            prepared.push((heading, rendered, columns));
        }
    }
    prepared
}

fn select_rows<'a>(
    prepared: &'a [PreparedSheet],
    mut remaining: usize,
    select_until: Instant,
    truncated: &mut bool,
) -> Vec<SheetSelection<'a>> {
    // All rows are already read within the physical limits. Share the rendering
    // budget across sheets before giving any sheet its remaining bulk rows.
    let mut choices: Vec<_> = prepared
        .iter()
        .map(|(h, rows, columns)| {
            let ready = rows.iter().take_while(|_| {
                let within_budget = Instant::now() < select_until;
                *truncated |= !within_budget;
                within_budget
            });
            SheetSelection::new(h, ready, columns)
        })
        .collect();
    let raw_cost: usize = choices.iter().map(|sheet| sheet.raw_cost).sum();
    let raw_slots: usize = choices.iter().map(|sheet| sheet.raw_slots).sum();
    let mut slots = MAX_CONTENT_UNITS - 1;
    let all_raw_fit = raw_cost <= remaining && raw_slots <= slots;
    for choice in &mut choices {
        if all_raw_fit {
            for row in choice.rows.iter_mut().filter(|r| r.raw()) {
                row.selected = true;
                choice.covered = row.required;
                choice.covered_slots = row.prefix_slots;
            }
        } else if let Some(i) = choice
            .rows
            .iter()
            .position(|r| r.raw() && r.source.kind.is_usable())
        {
            let first = &choice.rows[i];
            let displaces_signal = first.priority() == 5
                && choice.rows[i + 1..].iter().any(|r| {
                    let cost = r.cost + r.required;
                    cost <= remaining
                        && r.prefix_slots < slots
                        && (cost + first.cost > remaining || r.prefix_slots + 1 == slots)
                        && r.raw()
                        && r.source.kind.is_usable()
                        && r.priority() < 5
                });
            if !displaces_signal {
                choice.admit(i, &mut remaining, &mut slots);
            }
        }
    }
    if all_raw_fit {
        remaining -= raw_cost;
        slots -= raw_slots;
    }
    let mut orders = Vec::new();
    let mut cheapest = usize::MAX;
    for choice in &choices {
        let mut order: [Vec<usize>; 7] = Default::default();
        if slots > 0 && remaining > 0 && Instant::now() < select_until {
            for (i, row) in choice.rows.iter().enumerate() {
                if row.source.kind.is_usable() && !row.selected && row.cost <= remaining {
                    cheapest = cheapest.min(row.cost);
                    let priority = if !row.raw() && raw_slots >= MAX_CONTENT_UNITS {
                        6
                    } else {
                        row.priority()
                    };
                    order[priority].push(i);
                }
            }
        }
        orders.push(order.into_iter().flatten());
    }
    while slots > 0 && remaining >= cheapest && Instant::now() < select_until {
        let mut progress = false;
        for (choice, order) in choices.iter_mut().zip(&mut orders) {
            if let Some(row) = order.next() {
                choice.admit(row, &mut remaining, &mut slots);
                progress = true;
                if remaining < cheapest {
                    break;
                }
            }
        }
        if !progress {
            break;
        }
    }
    if slots == 0 && all_raw_fit {
        *truncated |= choices
            .iter()
            .flat_map(|c| &c.rows)
            .any(|r| !r.selected && r.source.cells.is_empty() && r.cost <= remaining);
    }
    choices
}

fn write_selected(
    builder: &mut AuditTextBuilder,
    choices: Vec<SheetSelection<'_>>,
    deadline: Instant,
    truncated: &mut bool,
) {
    for choice in choices {
        if choice.covered > 0 {
            builder.push(choice.heading, ContentUnitKind::Heading, vec![]);
        }
        for candidate in choice.rows {
            let row = candidate.source;
            if !candidate.included(choice.covered) {
                *truncated |= !row.cells.is_empty();
                continue;
            }
            if Instant::now() >= deadline {
                *truncated = true;
                break;
            }
            if let Some(field) = &candidate.field {
                let (text, ranges) = field.render(&row.ranges[0].label);
                builder.push(&text, row.kind, ranges);
                continue;
            }
            builder.push(&row.text, row.kind, row.ranges.clone());
            if let Some(separator) = &row.separator {
                builder.push(separator, ContentUnitKind::TableHeader, row.ranges.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gaps_do_not_shift_physical_rows_or_promote_the_first_survivor() {
        let mut sample = crate::office::spreadsheet::SheetSample::new("表", 8);
        sample.gap(1);
        sample.observe(2, vec![(1, "甲"), (26, "10")], false, false);
        sample.observe(3, vec![(26, "10")], true, true);
        sample.gap(4);
        sample.observe(5, vec![(1, "姓名"), (26, "金额")], false, false);
        sample.observe(6, vec![(26, "0")], true, false);
        sample.observe(7, vec![(1, "乙"), (26, "18")], false, false);
        let sheet = sample.finish(2, 16);
        assert!(sheet.truncated);
        let mut builder = AuditTextBuilder::new(4096, "xlsx");
        let mut limited = false;
        let parts = prepare_sheets(
            vec![sheet],
            &mut builder,
            Instant::now() + std::time::Duration::from_secs(5),
            &mut limited,
        );
        assert!(!limited);
        assert_eq!(parts.len(), 2);
        let rows: Vec<_> = parts
            .iter()
            .flat_map(|(_, rows, _)| rows)
            .map(|r| (r.ranges[0].start, r.kind))
            .collect();
        assert_eq!(
            rows,
            [
                (2, ContentUnitKind::TableRow),
                (3, ContentUnitKind::Total),
                (5, ContentUnitKind::TableHeader),
                (6, ContentUnitKind::Placeholder),
                (7, ContentUnitKind::TableRow),
            ]
        );
    }

    #[test]
    fn expired_selection_does_not_expand_fields_or_claim_complete_coverage() {
        let prepared = vec![(
            "Sheet".into(),
            vec![XlsxRow {
                kind: ContentUnitKind::Total,
                text: "A1=合计 | Z1=20".into(),
                cells: vec!["合计".into(), "20".into()],
                ranges: vec![],
                separator: None,
            }],
            vec![(1, "A".into()), (26, "Z".into())],
        )];
        let mut limited = false;
        let sheets = select_rows(&prepared, 100, Instant::now(), &mut limited);
        assert!(limited && sheets[0].rows.is_empty());
        assert_eq!(sheets[0].covered, 0);
    }

    #[test]
    fn formula_padding_is_never_a_required_header() {
        let rows = [
            ContentUnitKind::TableHeader,
            ContentUnitKind::Placeholder,
            ContentUnitKind::TableRow,
        ]
        .map(|kind| XlsxRow {
            kind,
            text: "row".into(),
            ranges: vec![],
            separator: None,
            cells: vec![],
        });
        let mut selection = SheetSelection::new("Sheet", rows.iter(), &[]);
        let mut budget = "Sheet\n".len() + rows[0].chars() + rows[2].chars();
        let mut slots = 3;
        selection.admit(2, &mut budget, &mut slots);
        let included: Vec<_> = selection
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, row)| row.included(selection.covered).then_some(i))
            .collect();
        assert_eq!(included, [0, 2]);
        assert_eq!(budget, 0);
        assert_eq!(slots, 0);
    }
}
