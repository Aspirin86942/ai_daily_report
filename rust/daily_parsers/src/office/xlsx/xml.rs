use crate::office::parts::{
    attr_value, attributes, unescape_text, MAX_CELL_BYTES, MAX_ROW_BYTES, MAX_XML_DEPTH,
};
use quick_xml::errors::SyntaxError;
use quick_xml::events::{BytesStart, Event};
use std::borrow::Cow;
use std::collections::HashMap;
use std::time::Instant;

#[cfg(test)]
mod tests;

#[derive(Debug, Clone)]
pub(super) struct SheetRef {
    pub(super) name: String,
    pub(super) rel_id: String,
}

pub(super) struct Cell<'a> {
    capture: bool,
    start: u64,
    pub(super) column: usize,
    pub(super) shared: bool,
    pub(super) text: Cow<'a, str>,
    pub(super) formula: Cow<'a, str>,
    field: CellField,
}

enum CellField {
    Ignore,
    Text,
    Formula,
}

const MAX_TEXT_BYTES: usize = 128 * 1024;

/// Sample cheap XML events together. Large tokens and completed rows still
/// check the wall clock before decoding or emitting evidence.
struct XmlDeadline {
    end: Option<Instant>,
    events_left: u8,
    next_byte_check: u64,
}

impl XmlDeadline {
    fn new(end: Option<Instant>) -> Self {
        Self {
            end,
            events_left: 0,
            next_byte_check: 0,
        }
    }

    fn expired(&mut self, position: u64, boundary: bool) -> bool {
        let Some(end) = self.end else { return false };
        if self.events_left != 0 && position < self.next_byte_check && !boundary {
            self.events_left -= 1;
            return false;
        }
        self.events_left = u8::MAX;
        self.next_byte_check = position.saturating_add(16 * 1024);
        Instant::now() >= end
    }
}

pub(super) fn parse_workbook_sheets(
    xml: &str,
    max_sheets: usize,
    deadline: Instant,
) -> Result<(Vec<SheetRef>, bool), String> {
    let mut sheets = Vec::new();
    let finished = visit_directory(xml, b"sheet", deadline, |e| {
        let name = attr_value(&e, b"name")?.unwrap_or_else(|| "Sheet".to_string());
        let rel_id = attr_value(&e, b"id")?.unwrap_or_default();
        if !rel_id.is_empty() {
            if sheets.len() >= max_sheets {
                return Ok(false);
            }
            sheets.push(SheetRef { name, rel_id });
        }
        Ok(true)
    })?;
    Ok((sheets, !finished))
}

pub(super) fn parse_workbook_relationships(
    xml: &str,
    deadline: Instant,
) -> Result<HashMap<String, Option<String>>, String> {
    let mut relationships = HashMap::new();
    let finished = visit_directory(xml, b"Relationship", deadline, |e| {
        let [id, target, mode, kind] =
            attributes(&e, [b"Id", b"Target", b"TargetMode", b"Type"], false)?;
        if let Some(id) = id {
            let path = target.filter(|t| {
                mode.is_none_or(|m| m.eq_ignore_ascii_case("Internal"))
                    && !t.is_empty()
                    && !t.contains([':', '\\'])
                    && !t.starts_with("//")
                    && kind.is_none_or(|k| k.rsplit('/').next() == Some("worksheet"))
            });
            relationships
                .entry(id.into_owned())
                .and_modify(|v| *v = None)
                .or_insert_with(|| path.map(|t| normalize_sheet_target(&t)));
        }
        Ok(true)
    })?;
    if !finished {
        return Err("XLSX relationship parsing reached its deadline".into());
    }
    Ok(relationships)
}

fn visit_directory(
    xml: &str,
    tag: &[u8],
    deadline: Instant,
    mut visit: impl FnMut(BytesStart<'_>) -> Result<bool, String>,
) -> Result<bool, String> {
    let mut xml = WorksheetXml::new(xml.as_bytes(), Some(deadline), None);
    xml.reader.config_mut().trim_text(true);
    while let Some(event) = xml.next(|_| false)? {
        match event {
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == tag => {
                if !visit(e)? {
                    return Ok(false);
                }
            }
            Event::Eof => return Ok(true),
            _ => {}
        }
    }
    Ok(false)
}

fn normalize_sheet_target(target: &str) -> String {
    let target = target.trim_start_matches('/');
    if target.starts_with("xl/") {
        target.to_string()
    } else {
        format!("xl/{target}")
    }
}

struct WorksheetXml<'a> {
    reader: quick_xml::Reader<&'a [u8]>,
    namespaces: quick_xml::name::NamespaceResolver,
    default_sheet: bool,
    clock: XmlDeadline,
    partial_at: Option<u64>,
    depth: usize,
    text_parent: usize,
}

impl<'a> WorksheetXml<'a> {
    fn new(input: &'a [u8], deadline: Option<Instant>, partial_at: Option<u64>) -> Self {
        Self {
            reader: quick_xml::Reader::from_reader(input),
            namespaces: Default::default(),
            default_sheet: true,
            clock: XmlDeadline::new(deadline),
            partial_at,
            depth: 0,
            text_parent: 0,
        }
    }

    fn spreadsheet_tag(&self, tag: &BytesStart<'_>) -> bool {
        let name = tag.name();
        if name.as_ref().len() == 1 || name.prefix().is_none() {
            return self.default_sheet;
        }
        self.sheet_namespace(name)
    }

    fn visible_text(&self, tag: &BytesStart<'_>) -> bool {
        self.text_parent != 0
            && self.depth == self.text_parent + 1
            && tag.local_name().as_ref() == b"t"
            && self.spreadsheet_tag(tag)
    }

    fn sheet_namespace(&self, name: quick_xml::name::QName<'_>) -> bool {
        use quick_xml::name::ResolveResult;
        match self.namespaces.resolve_element(name).0 {
            ResolveResult::Unbound => true,
            ResolveResult::Bound(ns) => matches!(
                ns.as_ref(),
                b"http://schemas.openxmlformats.org/spreadsheetml/2006/main"
                    | b"http://purl.oclc.org/ooxml/spreadsheetml/main"
            ),
            ResolveResult::Unknown(_) => false,
        }
    }

    // An unfinished token or trailing character can be discarded only at a sampling boundary.
    fn next(
        &mut self,
        checkpoint: impl FnOnce(&Event<'_>) -> bool,
    ) -> Result<Option<Event<'a>>, String> {
        if usize::from(self.namespaces.level()) > self.depth {
            self.namespaces.set_level(self.depth as u16);
            self.default_sheet = self.sheet_namespace(quick_xml::name::QName(b"c"));
        }
        let result = self.reader.read_event();
        // For an unterminated tag quick-xml reports its opening position even after
        // consuming the entire bounded input. Check the actual BufRead boundary too.
        let at_cut = self.partial_at.is_some_and(|n| {
            self.reader.buffer_position() >= n || self.reader.get_ref().is_empty()
        });
        let event = match result {
            // The slice reader keeps its position at the opening tag for an
            // incomplete token. An Unclosed error still proves it reached EOF.
            Err(quick_xml::Error::Syntax(syntax))
                if self.partial_at.is_some()
                    && match syntax {
                        SyntaxError::InvalidBangMarkup => *self.reader.get_ref() == b"<!",
                        SyntaxError::UnclosedDoctype => false,
                        _ => true,
                    } =>
            {
                Event::Eof
            }
            Err(
                quick_xml::Error::Syntax(_)
                | quick_xml::Error::IllFormed(quick_xml::errors::IllFormedError::UnclosedReference),
            ) if at_cut => Event::Eof,
            Err(e) => return Err(e.to_string()),
            Ok(Event::Text(e))
                if at_cut
                    && std::str::from_utf8(e.as_ref())
                        .is_err_and(|err| err.error_len().is_none()) =>
            {
                Event::Eof
            }
            Ok(Event::Eof) if self.partial_at.is_none() && self.depth != 0 => {
                return Err("unexpected end of worksheet XML".into());
            }
            Ok(event) => {
                match &event {
                    Event::Start(e) | Event::Empty(e) => {
                        if e.len() > 512 * 1024 {
                            return Err("spreadsheet XML element limit".into());
                        }
                        let attrs = e.attributes_raw();
                        if attrs.len() >= 8
                            && attrs.contains(&b'x')
                            && attrs.windows(5).any(|s| s == b"xmlns")
                        {
                            self.namespaces.set_level(self.depth as u16);
                            self.namespaces.push(e).map_err(|e| e.to_string())?;
                            self.default_sheet = self.sheet_namespace(quick_xml::name::QName(b"c"));
                        }
                        if matches!(event, Event::Start(_)) {
                            self.depth += 1;
                            let string_node = match (self.depth, e.local_name().as_ref()) {
                                (2, b"si") | (5, b"is") => self.text_parent == 0,
                                (3 | 6, b"r") => self.text_parent + 1 == self.depth,
                                _ => false,
                            };
                            if string_node && self.spreadsheet_tag(e) {
                                self.text_parent = self.depth;
                            }
                            if self.depth > MAX_XML_DEPTH {
                                return Err("spreadsheet XML nesting limit".into());
                            }
                        }
                    }
                    Event::DocType(_) => {
                        return Err("spreadsheet XML document type is unsupported".into())
                    }
                    Event::End(_) => {
                        if self.depth == self.text_parent {
                            self.text_parent = match self.depth {
                                3 | 6 => self.depth - 1,
                                _ => 0,
                            };
                        }
                        self.depth = self.depth.saturating_sub(1);
                    }
                    _ => {}
                }
                event
            }
        };
        let timed_out = self
            .clock
            .expired(self.reader.buffer_position(), checkpoint(&event));
        Ok((!timed_out).then_some(event))
    }
}

pub(super) fn visit_sheet_rows(
    input: &[u8],
    row_limit: usize,
    col_limit: usize,
    deadline: Option<Instant>,
    partial_at: Option<u64>,
    mut sink: impl FnMut(u64, &[Cell<'_>]) -> Result<bool, String>,
) -> Result<bool, String> {
    let mut xml = WorksheetXml::new(input, deadline, partial_at);
    let mut read_count = 0;
    let mut current_row_number = 0;
    let mut row_anchor = None;
    let mut last_column = 0;
    let mut row = Vec::new();
    let mut row_start = None;
    let mut skip_row = false;
    let mut current_cell: Option<Cell<'_>> = None;
    let mut truncated = false;
    let mut in_data = false;
    let mut seen_rows = Vec::<u64>::new();
    let mut seen_columns = Vec::<u32>::new();
    if xml.clock.expired(0, true) {
        return Ok(true);
    }
    loop {
        let start = xml.reader.buffer_position();
        let Some(event) = xml
            .next(|event| {
                matches!(event, Event::Eof)
                    || matches!(event, Event::End(e) if e.local_name().as_ref() == b"row")
            })
            .map_err(|e| format!("worksheet XML error: {e}"))?
        else {
            return Ok(true);
        };
        let end = xml.reader.buffer_position();
        if current_cell
            .as_ref()
            .is_some_and(|cell| end - cell.start > MAX_CELL_BYTES as u64)
            || row_start.is_some_and(|start| end - start > MAX_ROW_BYTES as u64)
        {
            skip_row = true;
        }
        let empty = matches!(event, Event::Empty(_));
        let level = xml.depth + usize::from(empty);
        let mut closed = false;
        match event {
            Event::Start(e) | Event::Empty(e)
                if level == 1
                    && (e.local_name().as_ref() != b"worksheet" || !xml.spreadsheet_tag(&e)) =>
            {
                return Ok(true);
            }
            Event::Start(e) if level == 2 && e.local_name().as_ref() == b"sheetData" => {
                in_data = xml.spreadsheet_tag(&e)
            }
            Event::End(e) if xml.depth == 1 && e.local_name().as_ref() == b"sheetData" => {
                in_data = false
            }
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == b"row" => {
                if !in_data || level != 3 || !xml.spreadsheet_tag(&e) {
                    truncated = true;
                    skip_row = true;
                    continue;
                }
                if read_count >= row_limit {
                    truncated = true;
                    break;
                }
                row_start = Some(start);
                closed = empty;
                skip_row = false;
                let [address] = attributes(&e, [b"r"], false)?;
                row_anchor = address
                    .map(|v| {
                        v.parse::<u64>()
                            .ok()
                            .filter(|n| (1..=1_048_576).contains(n))
                            .ok_or("invalid worksheet row number")
                    })
                    .transpose()?;
                current_row_number = row_anchor.unwrap_or(current_row_number + 1);
                read_count += 1;
                last_column = 0;
                row.clear();
            }
            Event::End(e)
                if row_start.is_some() && xml.depth == 2 && e.local_name().as_ref() == b"row" =>
            {
                closed = true
            }
            Event::Start(e) | Event::Empty(e)
                if row_start.is_some() && e.local_name().as_ref() == b"c" =>
            {
                if level != 4 || !xml.spreadsheet_tag(&e) {
                    skip_row = true;
                    continue;
                }
                let [address, kind] = attributes(&e, [b"r", b"t"], false)?;
                let column_index = if let Some(address) = address {
                    let (column, row) =
                        cell_position(&address).ok_or("invalid worksheet cell reference")?;
                    if row_anchor.is_some_and(|n| n != row) {
                        return Err("worksheet row disagrees with cell reference".into());
                    }
                    current_row_number = row;
                    row_anchor = Some(row);
                    column
                } else {
                    last_column + 1
                };
                last_column = column_index;
                truncated |= column_index > col_limit;
                if column_index <= col_limit {
                    if column_index >= seen_columns.len() {
                        seen_columns.resize(column_index + 1, 0);
                    }
                    let stamp = &mut seen_columns[column_index];
                    skip_row |= *stamp == read_count as u32;
                    *stamp = read_count as u32;
                }
                let capture = !skip_row && column_index <= col_limit;
                if !empty {
                    current_cell = Some(Cell {
                        capture,
                        start,
                        column: column_index,
                        shared: kind.as_deref() == Some("s"),
                        text: Cow::default(),
                        formula: Cow::default(),
                        field: CellField::Ignore,
                    });
                }
            }
            Event::End(e) if xml.depth == 3 && e.local_name().as_ref() == b"c" => {
                if let Some(cell) = current_cell.take().filter(|c| {
                    c.capture && !skip_row && (!c.text.is_empty() || !c.formula.is_empty())
                }) {
                    row.push(cell);
                }
            }
            Event::Start(tag) => {
                if let Some(cell) = current_cell.as_mut() {
                    match tag.local_name().as_ref() {
                        b"v" if level == 5 && xml.spreadsheet_tag(&tag) => {
                            cell.field = CellField::Text
                        }
                        b"t" if xml.visible_text(&tag) => cell.field = CellField::Text,
                        b"f" if level == 5 && xml.spreadsheet_tag(&tag) => {
                            cell.field = CellField::Formula
                        }
                        _ => {}
                    }
                }
            }
            Event::End(tag) if matches!(tag.local_name().as_ref(), b"v" | b"t" | b"f") => {
                if let Some(cell) = current_cell.as_mut() {
                    cell.field = CellField::Ignore;
                }
            }
            event @ (Event::Text(_) | Event::GeneralRef(_) | Event::CData(_)) if !skip_row => {
                if let Some(cell) = current_cell.as_mut().filter(|cell| cell.capture) {
                    let out = match cell.field {
                        CellField::Ignore => continue,
                        CellField::Text => &mut cell.text,
                        CellField::Formula => &mut cell.formula,
                    };
                    skip_row = !append_text(out, event)?;
                }
            }
            Event::Eof => break,
            _ => {}
        }
        if closed {
            row_start = None;
            if current_row_number > 1_048_576 {
                if empty {
                    truncated = true;
                    continue;
                }
                return Err("invalid worksheet row number".into());
            }
            let index = current_row_number as usize - 1;
            if index / 64 >= seen_rows.len() {
                seen_rows.resize(index / 64 + 1, 0);
            }
            let word = &mut seen_rows[index / 64];
            let bit = 1 << (index % 64);
            skip_row |= *word & bit != 0;
            *word |= bit;
            if skip_row {
                truncated = true;
                row.clear();
            }
            if (skip_row || !row.is_empty()) && !sink(current_row_number, &row)? {
                return Ok(true);
            }
        }
    }

    Ok(truncated || partial_at.is_some())
}

pub(super) fn vertical_sum_formula(formula: &str, row: u64) -> bool {
    let normalized = formula.replace([' ', '$'], "").to_ascii_uppercase();
    let start = normalized
        .find("SUM(")
        .map(|position| position + 4)
        .or_else(|| normalized.find("SUBTOTAL(").map(|position| position + 9));
    let Some(start) = start else {
        return false;
    };
    let Some(end) = normalized[start..].find(')') else {
        return false;
    };
    let range = normalized[start..start + end]
        .rsplit(',')
        .next()
        .unwrap_or("");
    let Some((from, to)) = range.split_once(':') else {
        return false;
    };
    fn reference(value: &str) -> Option<(&str, u64)> {
        let column_len = value.bytes().take_while(u8::is_ascii_alphabetic).count();
        let (column, number) = value.split_at(column_len);
        (!column.is_empty())
            .then(|| number.parse::<u64>().ok().map(|n| (column, n)))
            .flatten()
    }
    match (reference(from), reference(to)) {
        (Some((first_col, first)), Some((last_col, last))) => {
            first_col == last_col && first > 0 && first < last && last < row
        }
        _ => false,
    }
}

fn append_text<'a>(target: &mut Cow<'a, str>, event: Event<'a>) -> Result<bool, String> {
    let text = match event {
        Event::GeneralRef(reference) if reference.len() > 32 => {
            return Err("invalid XML reference".into())
        }
        _ if event.len() > MAX_TEXT_BYTES => return Ok(false),
        event => unescape_text(event)?,
    };
    if target.len() + text.len() > MAX_TEXT_BYTES {
        return Ok(false);
    }
    if target.is_empty() {
        *target = text;
    } else {
        target.to_mut().push_str(&text);
    }
    Ok(true)
}

pub(super) fn read_string_table(
    input: &[u8],
    limit: usize,
    deadline: Option<Instant>,
    partial_at: Option<u64>,
) -> Result<(Vec<Option<String>>, bool), String> {
    let mut xml = WorksheetXml::new(input, deadline, partial_at);
    let mut result = Vec::new();
    let mut in_text = false;
    let mut current_text: Cow<'_, str> = Cow::default();
    let mut string_start = None;
    let mut skip_string = false;
    let mut limited = false;
    if xml.clock.expired(0, true) {
        return Ok((result, true));
    }
    loop {
        if result.len() >= limit {
            return Ok((result, true));
        }
        let start = xml.reader.buffer_position();
        let Some(event) = xml
            .next(|event| matches!(event, Event::Eof))
            .map_err(|e| format!("sharedStrings XML error: {e}"))?
        else {
            return Ok((result, true));
        };
        if string_start
            .is_some_and(|start| xml.reader.buffer_position() - start > MAX_CELL_BYTES as u64)
        {
            skip_string = true;
        }
        let level = xml.depth + usize::from(matches!(event, Event::Empty(_)));
        match event {
            Event::Start(ref e) | Event::Empty(ref e)
                if level == 1 && (e.local_name().as_ref() != b"sst" || !xml.spreadsheet_tag(e)) =>
            {
                return Err("invalid XLSX shared string table".into());
            }
            Event::Start(ref e) | Event::Empty(ref e) if e.local_name().as_ref() == b"si" => {
                if !xml.spreadsheet_tag(e) {
                    limited = true;
                    continue;
                }
                if string_start.is_some() {
                    return Err("nested XLSX shared string".into());
                }
                if level != 2 {
                    limited = true;
                    continue;
                }
                if matches!(event, Event::Empty(_)) {
                    result.push(Some(String::new()));
                    continue;
                }
                string_start = Some(start);
                skip_string = false;
                current_text = Cow::default();
            }
            Event::End(e)
                if string_start.is_some() && xml.depth == 1 && e.local_name().as_ref() == b"si" =>
            {
                limited |= skip_string;
                if current_text.trim().is_empty() {
                    current_text = Cow::default();
                }
                result.push((!skip_string).then(|| std::mem::take(&mut current_text).into_owned()));
                string_start = None;
            }
            Event::Start(e) if string_start.is_some() && xml.visible_text(&e) => {
                in_text = true;
            }
            Event::End(e) if e.local_name().as_ref() == b"t" => {
                in_text = false;
            }
            event @ (Event::Text(_) | Event::GeneralRef(_) | Event::CData(_))
                if string_start.is_some() && in_text && !skip_string =>
            {
                skip_string = !append_text(&mut current_text, event)?;
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok((result, limited || partial_at.is_some()))
}

fn cell_position(address: &str) -> Option<(usize, u64)> {
    let width = address.bytes().take_while(u8::is_ascii_alphabetic).count();
    if !(1..=3).contains(&width) {
        return None;
    }
    let (letters, digits) = address.split_at(width);
    let mut column = 0;
    for c in letters.bytes() {
        column = column * 26 + usize::from(c.to_ascii_uppercase() - b'A' + 1);
    }
    let row = digits.parse::<u64>().ok()?;
    (column <= 16_384 && (1..=1_048_576).contains(&row)).then_some((column, row))
}
