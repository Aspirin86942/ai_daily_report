use crate::office::parts::{
    attributes, unescape_text, MAX_CELL_BYTES, MAX_ROW_BYTES, MAX_XML_DEPTH,
};
use crate::settings::{MAX_SHEET_COLUMNS, MAX_SHEET_ROWS};
use office_oxide::core::xml::ns;
use quick_xml::errors::SyntaxError;
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::ResolveResult;
use std::borrow::Cow;
use std::collections::HashMap;
use std::time::Instant;

#[cfg(test)]
mod tests;

#[derive(Debug, Clone)]
pub(super) struct SheetRef {
    pub(super) name: String,
    rel_id: String,
    sheet_id: Option<u32>,
}

pub(super) struct Cell<'a> {
    capture: bool,
    start: u64,
    pub(super) column: usize,
    pub(super) shared: bool,
    pub(super) text: Cow<'a, str>,
    pub(super) formula: Cow<'a, str>,
}

const MAX_ELEMENT_BYTES: usize = 512 * 1024;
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
    let mut limited = false;
    let finished = visit_directory(
        xml,
        &[b"workbook", b"sheets", b"sheet"],
        deadline,
        |xml, e| {
            if sheets.len() >= max_sheets {
                return Ok(false);
            }
            let [name, id, number] = xml.directory_attributes(e, [b"name", b"id", b"sheetId"])?;
            let sheet_id = number
                .as_deref()
                .and_then(|s| s.parse().ok())
                .filter(|&id| id > 0);
            let Some((name, rel_id)) = name.zip(id).filter(|(name, id)| {
                !name.is_empty() && !id.is_empty() && (number.is_none() || sheet_id.is_some())
            }) else {
                limited = true;
                return Ok(true);
            };
            sheets.push(SheetRef {
                name,
                rel_id,
                sheet_id,
            });
            Ok(true)
        },
    )?;
    Ok((sheets, limited || !finished))
}

pub(super) fn parse_workbook_relationships(
    xml: &str,
    deadline: Instant,
) -> Result<HashMap<String, Option<String>>, String> {
    let mut relationships = HashMap::new();
    let finished = visit_directory(
        xml,
        &[b"Relationships", b"Relationship"],
        deadline,
        |xml, e| {
            let [id, target, mode, kind] =
                xml.directory_attributes(e, [b"Id", b"Target", b"TargetMode", b"Type"])?;
            if let Some(id) = id {
                let path = target.filter(|t| {
                    mode.is_none_or(|m| m.eq_ignore_ascii_case("Internal"))
                        && !t.is_empty()
                        && !t.contains([':', '\\'])
                        && !t.starts_with("//")
                        && kind.as_deref().is_none_or(|k| {
                            k == "worksheet"
                                || k.as_bytes()
                                    .strip_suffix(b"/worksheet")
                                    .is_some_and(|uri| matches!(uri, ns::R | ns::STRICT_R))
                        })
                });
                relationships
                    .entry(id)
                    .and_modify(|v| *v = None)
                    .or_insert_with(|| path.map(|t| normalize_sheet_target(&t)));
            }
            Ok(true)
        },
    )?;
    if !finished {
        return Err("XLSX relationship parsing reached its deadline".into());
    }
    Ok(relationships)
}

pub(super) fn sheet_paths<'a>(
    sheets: &[SheetRef],
    links: &'a HashMap<String, Option<String>>,
) -> Vec<Option<&'a str>> {
    let mut paths = Vec::with_capacity(sheets.len());
    let mut names = HashMap::new();
    let mut numbers = HashMap::new();
    let mut targets = HashMap::new();
    for (index, sheet) in sheets.iter().enumerate() {
        let path = links.get(&sheet.rel_id).and_then(Option::as_deref);
        paths.push(path);
        for previous in [
            names.insert(sheet.name.to_lowercase(), index),
            sheet.sheet_id.and_then(|id| numbers.insert(id, index)),
            path.and_then(|p| targets.insert(p.to_ascii_lowercase(), index)),
        ]
        .into_iter()
        .flatten()
        {
            paths[previous] = None;
            paths[index] = None;
        }
    }
    paths
}

fn visit_directory(
    xml: &str,
    path: &[&[u8]],
    deadline: Instant,
    mut visit: impl FnMut(&WorksheetXml<'_>, &BytesStart<'_>) -> Result<bool, String>,
) -> Result<bool, String> {
    let mut xml = WorksheetXml::new(xml.as_bytes(), Some(deadline), None);
    xml.reader.config_mut().trim_text(true);
    let mut parent = 0;
    while let Some(event) = xml.next(|_| false)? {
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let level = xml.depth + usize::from(matches!(event, Event::Empty(_)));
                if level == 1 && !xml.bind_root(e, path[0]) {
                    return Err("invalid XLSX directory root".into());
                }
                if level != parent + 1
                    || e.local_name().as_ref() != path[parent]
                    || !xml.spreadsheet_tag(e)
                {
                    continue;
                }
                if level == path.len() {
                    if !visit(&xml, e)? {
                        return Ok(false);
                    }
                } else if matches!(event, Event::Start(_)) {
                    parent = level;
                }
            }
            Event::End(_) => parent = parent.min(xml.depth),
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
    root_ns: Option<&'static [u8]>,
    default_sheet: bool,
    clock: XmlDeadline,
    partial_at: Option<u64>,
    depth: usize,
    text_parent: usize,
    value_depth: usize,
}

impl<'a> WorksheetXml<'a> {
    fn directory_attributes<const N: usize>(
        &self,
        tag: &BytesStart<'_>,
        names: [&[u8]; N],
    ) -> Result<[Option<String>; N], String> {
        let mut fields = [const { None }; N];
        for attr in tag.attributes().with_checks(false) {
            let attr = attr.map_err(|e| e.to_string())?;
            let key = if attr.key.local_name().as_ref() == b"id" {
                match self.namespaces.resolve_attribute(attr.key).0 {
                    ResolveResult::Bound(uri) if matches!(uri.0, ns::R | ns::STRICT_R) => b"id",
                    ResolveResult::Unbound if self.root_ns == Some(b"") => b"id",
                    _ => continue,
                }
            } else {
                attr.key.as_ref()
            };
            if let Some(i) = names.iter().position(|&name| name == key) {
                if fields[i].is_some() {
                    return Err("ambiguous XLSX directory attribute".into());
                }
                fields[i] = Some(
                    attr.decoded_and_normalized_value(
                        quick_xml::XmlVersion::Implicit1_0,
                        tag.decoder(),
                    )
                    .map_err(|e| e.to_string())?
                    .into_owned(),
                );
            }
        }
        Ok(fields)
    }

    fn new(input: &'a [u8], deadline: Option<Instant>, partial_at: Option<u64>) -> Self {
        Self {
            reader: quick_xml::Reader::from_reader(input),
            namespaces: Default::default(),
            root_ns: None,
            default_sheet: false,
            clock: XmlDeadline::new(deadline),
            partial_at,
            depth: 0,
            text_parent: 0,
            value_depth: 0,
        }
    }

    fn bind_root(&mut self, tag: &BytesStart<'_>, expected: &[u8]) -> bool {
        if self.root_ns.is_some() || tag.local_name().as_ref() != expected {
            return false;
        }
        self.root_ns = match self.namespaces.resolve_element(tag.name()).0 {
            ResolveResult::Unbound => Some(b""),
            ResolveResult::Bound(uri) if expected == b"Relationships" => {
                (uri.0 == ns::RELATIONSHIPS).then_some(ns::RELATIONSHIPS)
            }
            ResolveResult::Bound(uri) => [ns::SML, ns::STRICT_SML]
                .into_iter()
                .find(|&valid| uri.0 == valid),
            ResolveResult::Unknown(_) => None,
        };
        self.default_sheet = self.sheet_namespace(quick_xml::name::QName(b"c"));
        self.root_ns.is_some()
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
        match self.namespaces.resolve_element(name).0 {
            ResolveResult::Unbound => self.root_ns == Some(b""),
            ResolveResult::Bound(ns) => self.root_ns == Some(ns.0),
            ResolveResult::Unknown(_) => false,
        }
    }

    // 只有采样窗口才允许忽略末尾未完成的标记或字符，其他语法错误必须上报。
    fn read_bounded_event(&mut self) -> Result<Event<'a>, String> {
        let result = self.reader.read_event();
        // For an unterminated tag quick-xml reports its opening position even after
        // consuming the entire bounded input. Check the actual BufRead boundary too.
        let at_cut = self.partial_at.is_some_and(|n| {
            self.reader.buffer_position() >= n || self.reader.get_ref().is_empty()
        });
        match result {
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
                Ok(Event::Eof)
            }
            Err(
                quick_xml::Error::Syntax(_)
                | quick_xml::Error::IllFormed(quick_xml::errors::IllFormedError::UnclosedReference),
            ) if at_cut => Ok(Event::Eof),
            Err(e) => Err(e.to_string()),
            Ok(Event::Text(e))
                if at_cut
                    && std::str::from_utf8(e.as_ref())
                        .is_err_and(|err| err.error_len().is_none()) =>
            {
                Ok(Event::Eof)
            }
            Ok(Event::Eof) if self.partial_at.is_none() && self.depth != 0 => {
                Err("unexpected end of worksheet XML".into())
            }
            Ok(event) => Ok(event),
        }
    }

    fn enter_element(&mut self, tag: &BytesStart<'_>, empty: bool) -> Result<(), String> {
        if tag.len() > MAX_ELEMENT_BYTES {
            return Err("spreadsheet XML element limit".into());
        }
        let attrs = tag.attributes_raw();
        if attrs.len() >= 8 && attrs.contains(&b'x') && attrs.windows(5).any(|s| s == b"xmlns") {
            self.namespaces.set_level(self.depth as u16);
            self.namespaces.push(tag).map_err(|e| e.to_string())?;
            self.default_sheet = self.sheet_namespace(quick_xml::name::QName(b"c"));
        }
        // 空元素的命名空间对当前事件有效，但不会打开新的文本或值范围。
        if empty {
            return Ok(());
        }
        self.depth += 1;
        let string_node = match (self.depth, tag.local_name().as_ref()) {
            (2, b"si") | (5, b"is") => self.text_parent == 0,
            (3 | 6, b"r") => self.text_parent + 1 == self.depth,
            _ => false,
        };
        if string_node && self.spreadsheet_tag(tag) {
            self.text_parent = self.depth;
        }
        if self.depth > MAX_XML_DEPTH {
            return Err("spreadsheet XML nesting limit".into());
        }
        Ok(())
    }

    fn next(
        &mut self,
        checkpoint: impl FnOnce(&Event<'_>) -> bool,
    ) -> Result<Option<Event<'a>>, String> {
        if usize::from(self.namespaces.level()) > self.depth {
            self.namespaces.set_level(self.depth as u16);
            self.default_sheet = self.sheet_namespace(quick_xml::name::QName(b"c"));
        }
        let event = self.read_bounded_event()?;
        match &event {
            Event::Start(tag) => self.enter_element(tag, false)?,
            Event::Empty(tag) => self.enter_element(tag, true)?,
            Event::DocType(_) => return Err("spreadsheet XML document type is unsupported".into()),
            Event::End(_) => {
                if self.depth == self.value_depth {
                    self.value_depth = 0;
                }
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
        let timed_out = self
            .clock
            .expired(self.reader.buffer_position(), checkpoint(&event));
        Ok((!timed_out).then_some(event))
    }
}

// 行号属于工作表，列去重标记属于本次物理读取。显式单元格可为未编号的行确定行号，
// 所以只在行结束时登记行号，不能在开始标签出现时就判定重复。
#[derive(Default)]
struct SheetPositions {
    rows_read: usize,
    number: u64,
    anchor: Option<u64>,
    last_column: usize,
    seen_rows: Vec<u64>,
    seen_columns: Vec<u32>,
}

impl SheetPositions {
    fn begin_row(&mut self, address: Option<&str>) -> Result<(), &'static str> {
        self.anchor = address
            .map(|v| {
                v.parse::<u64>()
                    .ok()
                    .filter(|n| (1..=MAX_SHEET_ROWS).contains(n))
                    .ok_or("invalid worksheet row number")
            })
            .transpose()?;
        self.number = self.anchor.unwrap_or(self.number + 1);
        self.rows_read += 1;
        self.last_column = 0;
        Ok(())
    }

    // 限额外的单元格也会推进位置并校验行号，但不占用列标记，也不因重复丢弃可见数据。
    fn next_column(
        &mut self,
        address: Option<&str>,
        limit: usize,
    ) -> Result<(usize, bool), &'static str> {
        let column = if let Some(address) = address {
            let (column, row) = cell_position(address).ok_or("invalid worksheet cell reference")?;
            if self.anchor.is_some_and(|n| n != row) {
                return Err("worksheet row disagrees with cell reference");
            }
            self.number = row;
            self.anchor = Some(row);
            column
        } else {
            self.last_column + 1
        };
        self.last_column = column;
        if column > limit {
            return Ok((column, false));
        }
        if column >= self.seen_columns.len() {
            self.seen_columns.resize(column + 1, 0);
        }
        let stamp = self.rows_read as u32;
        let previous = std::mem::replace(&mut self.seen_columns[column], stamp);
        Ok((column, previous == stamp))
    }

    fn finish_row(&mut self, empty: bool) -> Result<Option<(u64, bool)>, &'static str> {
        if self.number > MAX_SHEET_ROWS {
            // 超出网格的隐式自闭合行只标记截断，成对标签仍按原契约报错。
            return if empty {
                Ok(None)
            } else {
                Err("invalid worksheet row number")
            };
        }
        let index = self.number as usize - 1;
        if index / 64 >= self.seen_rows.len() {
            self.seen_rows.resize(index / 64 + 1, 0);
        }
        let word = &mut self.seen_rows[index / 64];
        let bit = 1 << (index % 64);
        let duplicate = *word & bit != 0;
        *word |= bit;
        Ok(Some((self.number, duplicate)))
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
    let mut positions = SheetPositions::default();
    let mut row = Vec::new();
    let mut row_start = None;
    let mut skip_row = false;
    let mut current_cell: Option<Cell<'_>> = None;
    let mut formula = false;
    let mut truncated = false;
    let mut in_data = false;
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
            Event::Start(e) | Event::Empty(e) if level == 1 && !xml.bind_root(&e, b"worksheet") => {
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
                    truncated |= row_start.is_none();
                    continue;
                }
                if positions.rows_read >= row_limit {
                    truncated = true;
                    break;
                }
                row_start = Some(start);
                closed = empty;
                skip_row = false;
                let [address] = attributes(&e, [b"r"], false)?;
                positions.begin_row(address.as_deref())?;
                row.clear();
            }
            Event::End(e)
                if row_start.is_some() && xml.depth == 2 && e.local_name().as_ref() == b"row" =>
            {
                closed = true
            }
            Event::Start(e) | Event::Empty(e)
                if level == 4
                    && row_start.is_some()
                    && e.local_name().as_ref() == b"c"
                    && xml.spreadsheet_tag(&e) =>
            {
                let [address, kind] = attributes(&e, [b"r", b"t"], false)?;
                let (column_index, duplicate) =
                    positions.next_column(address.as_deref(), col_limit)?;
                skip_row |= duplicate;
                truncated |= column_index > col_limit;
                let capture = !skip_row && column_index <= col_limit;
                if !empty {
                    current_cell = Some(Cell {
                        capture,
                        start,
                        column: column_index,
                        shared: kind.as_deref() == Some("s"),
                        text: Cow::default(),
                        formula: Cow::default(),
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
            Event::Start(tag) if current_cell.is_some() => {
                formula = match tag.local_name().as_ref() {
                    b"v" if level == 5 && xml.spreadsheet_tag(&tag) => false,
                    b"f" if level == 5 && xml.spreadsheet_tag(&tag) => true,
                    b"t" if xml.visible_text(&tag) => false,
                    _ => continue,
                };
                xml.value_depth = level;
            }
            event @ (Event::Text(_) | Event::GeneralRef(_) | Event::CData(_))
                if !skip_row && xml.depth == xml.value_depth =>
            {
                if let Some(cell) = current_cell.as_mut().filter(|cell| cell.capture) {
                    let out = if formula {
                        &mut cell.formula
                    } else {
                        &mut cell.text
                    };
                    skip_row = !append_text(out, event)?;
                }
            }
            Event::Eof => break,
            _ => {}
        }
        if closed {
            row_start = None;
            let Some((number, duplicate)) = positions.finish_row(empty)? else {
                truncated = true;
                continue;
            };
            skip_row |= duplicate;
            if skip_row {
                truncated = true;
                row.clear();
            }
            if (skip_row || !row.is_empty()) && !sink(number, &row)? {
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
                if level == 1 && !xml.bind_root(e, b"sst") =>
            {
                return Err("invalid XLSX shared string table".into());
            }
            Event::Start(ref e) | Event::Empty(ref e) if e.local_name().as_ref() == b"si" => {
                if !xml.spreadsheet_tag(e) {
                    limited = true;
                    continue;
                }
                if string_start.is_some() && level == 3 {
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
                xml.value_depth = xml.depth;
            }
            event @ (Event::Text(_) | Event::GeneralRef(_) | Event::CData(_))
                if string_start.is_some() && xml.depth == xml.value_depth && !skip_string =>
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
    (column <= MAX_SHEET_COLUMNS as usize && (1..=MAX_SHEET_ROWS).contains(&row))
        .then_some((column, row))
}
