use super::common::{check_time, ParseFailure, CONTENT_MISSING, INVALID_OFFICE};
use quick_xml::events::{BytesStart, Event};
use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::rc::Rc;
use std::time::{Duration, Instant};
use zip::read::ZipArchive;

const MAX_ENTRIES: u64 = 4096;
const MAX_DIRECTORY_BYTES: u64 = 4 * 1024 * 1024;
pub(super) const MAX_XML_DEPTH: usize = 96;
const MAX_XML_TOKEN: usize = 1024 * 1024;
pub(super) const MAX_CELL_BYTES: usize = 1024 * 1024;
pub(super) const MAX_ROW_BYTES: usize = 4 * 1024 * 1024;

pub(super) struct CheckedReader<R> {
    inner: R,
    deadline: Rc<Cell<Instant>>,
    remaining: Rc<Cell<usize>>,
}

impl<R> CheckedReader<R> {
    pub fn new(inner: R, deadline: Instant) -> Self {
        Self {
            inner,
            deadline: Rc::new(Cell::new(deadline)),
            remaining: Rc::new(Cell::new(64 * 1024 * 1024)),
        }
    }

    pub fn read_budget(&self) -> Rc<Cell<usize>> {
        Rc::clone(&self.remaining)
    }

    pub fn read_deadline(&self) -> Rc<Cell<Instant>> {
        Rc::clone(&self.deadline)
    }
}

impl<R: Read> Read for CheckedReader<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        check_time(self.deadline.get())?;
        let remaining = self.remaining.get();
        if remaining == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Office read limit",
            ));
        }
        let size = bytes.len().min(remaining);
        let read = self.inner.read(&mut bytes[..size])?;
        self.remaining.set(remaining - read);
        check_time(self.deadline.get())?;
        Ok(read)
    }
}

impl<R: Seek> Seek for CheckedReader<R> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        check_time(self.deadline.get())?;
        let remaining = self
            .remaining
            .get()
            .checked_sub(1)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Office seek limit"))?;
        self.remaining.set(remaining);
        let position = self.inner.seek(position)?;
        check_time(self.deadline.get())?;
        Ok(position)
    }
}

pub(super) fn open_package<R: Read + Seek>(
    mut reader: R,
    size: u64,
) -> Result<ZipArchive<PackageReader<R>>, String> {
    let (entries, directory_start, directory_bytes) =
        zip_directory_info(&mut reader, size).map_err(|e| e.to_string())?;
    reader
        .seek(SeekFrom::Start(directory_start))
        .map_err(|e| e.to_string())?;
    let mut directory = Vec::with_capacity(directory_bytes as usize + 22);
    directory.resize(directory_bytes as usize, 0);
    reader
        .read_exact(&mut directory)
        .map_err(|e| e.to_string())?;
    // The ZIP reader retries alternate end records when a directory is broken.
    // Give it only this bounded directory and one verified count.
    if directory
        .windows(4)
        .any(|v| matches!(v, b"PK\x05\x06" | b"PK\x06\x06" | b"PK\x06\x07"))
    {
        return Err("ambiguous ZIP directory".into());
    }
    directory.extend_from_slice(b"PK\x05\x06\0\0\0\0");
    directory.extend_from_slice(&(entries as u16).to_le_bytes());
    directory.extend_from_slice(&(entries as u16).to_le_bytes());
    directory.extend_from_slice(&(directory_bytes as u32).to_le_bytes());
    let start = u32::try_from(directory_start).map_err(|_| "ZIP directory offset limit")?;
    directory.extend_from_slice(&start.to_le_bytes());
    directory.extend_from_slice(&[0, 0]);
    let read_members = Rc::new(Cell::new(false));
    let archive = ZipArchive::new(PackageReader {
        source: reader,
        position: 0,
        directory_start,
        directory,
        read_members: Rc::clone(&read_members),
    })
    .map_err(|e| e.to_string())?;
    if archive.len() as u64 != entries || archive.offset() != 0 {
        return Err("inconsistent ZIP directory".into());
    }
    read_members.set(true);
    Ok(archive)
}

pub(super) struct PackageReader<R> {
    source: R,
    position: u64,
    directory_start: u64,
    directory: Vec<u8>,
    read_members: Rc<Cell<bool>>,
}

impl<R: Read + Seek> Read for PackageReader<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let read = if self.position >= self.directory_start {
            let offset = self.position - self.directory_start;
            self.directory
                .get(offset as usize..)
                .unwrap_or_default()
                .read(bytes)?
        } else {
            let distance = self.directory_start - self.position;
            let chunk = bytes.len().min(distance as usize);
            if self.read_members.get() {
                self.source.read(&mut bytes[..chunk])?
            } else {
                if distance.saturating_sub(chunk as u64) > 65_557 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "ZIP directory search limit",
                    ));
                }
                bytes[..chunk].fill(0);
                chunk
            }
        };
        self.position += read as u64;
        Ok(read)
    }
}

impl<R: Read + Seek> Seek for PackageReader<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let size = self.directory_start + self.directory.len() as u64;
        let position = match to {
            SeekFrom::Start(to) => Some(to),
            SeekFrom::End(to) => size.checked_add_signed(to),
            SeekFrom::Current(to) => self.position.checked_add_signed(to),
        };
        let position = position.ok_or(io::ErrorKind::InvalidInput)?;
        if self.read_members.get() && position < self.directory_start && position != self.position {
            self.source.seek(SeekFrom::Start(position))?;
        }
        self.position = position;
        Ok(position)
    }
}

fn zip_directory_info(reader: &mut (impl Read + Seek), size: u64) -> io::Result<(u64, u64, u64)> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid ZIP directory");
    let tail_len = size.min(22 + u64::from(u16::MAX));
    reader.seek(SeekFrom::Start(size - tail_len))?;
    let mut tail = vec![0; tail_len as usize];
    reader.read_exact(&mut tail)?;
    let offset = (0..tail.len().saturating_sub(21))
        .rev()
        .find(|&i| {
            tail[i..].starts_with(b"PK\x05\x06")
                && tail.len() - i == 22 + u16_at(&tail[i..], 20) as usize
        })
        .ok_or_else(invalid)?;
    let end = &tail[offset..];
    let mut count = u16_at(end, 10) as u64;
    let mut directory_bytes = u64::from(u32_at(end, 12));
    let mut directory_start = u64::from(u32_at(end, 16));
    let mut directory_end = size - tail_len + offset as u64;
    if u32_at(end, 4) != 0 || u16_at(end, 8) != u16_at(end, 10) {
        return Err(invalid());
    }
    // ZIP64 may be used even by small packages, so honor its locator when present.
    if directory_end >= 20 {
        reader.seek(SeekFrom::Start(directory_end - 20))?;
        let mut locator = [0; 20];
        reader.read_exact(&mut locator)?;
        if locator.starts_with(b"PK\x06\x07") {
            let zip64 = u64_at(&locator, 8);
            if u32_at(&locator, 4) != 0
                || u32_at(&locator, 16) != 1
                || zip64
                    .checked_add(56)
                    .is_none_or(|end| end > directory_end - 20)
            {
                return Err(invalid());
            }
            reader.seek(SeekFrom::Start(zip64))?;
            let mut record = [0; 56];
            reader.read_exact(&mut record)?;
            if !record.starts_with(b"PK\x06\x06")
                || u64_at(&record, 4) < 44
                || u64_at(&record, 16) != 0
                || u64_at(&record, 24) != u64_at(&record, 32)
            {
                return Err(invalid());
            }
            count = u64_at(&record, 32);
            directory_bytes = u64_at(&record, 40);
            directory_start = u64_at(&record, 48);
            directory_end = zip64;
        }
    }
    if count > MAX_ENTRIES
        || directory_bytes > MAX_DIRECTORY_BYTES
        || count * 46 > directory_bytes
        || directory_start.checked_add(directory_bytes) != Some(directory_end)
    {
        return Err(invalid());
    }
    Ok((count, directory_start, directory_bytes))
}

pub(super) fn u16_at(bytes: &[u8], start: usize) -> u16 {
    u16::from_le_bytes(bytes[start..start + 2].try_into().unwrap())
}
pub(super) fn u32_at(bytes: &[u8], start: usize) -> u32 {
    u32::from_le_bytes(bytes[start..start + 4].try_into().unwrap())
}
fn u64_at(bytes: &[u8], start: usize) -> u64 {
    u64::from_le_bytes(bytes[start..start + 8].try_into().unwrap())
}

pub(super) fn detect_format<R: Read + Seek>(
    zip: &ZipArchive<R>,
) -> Result<&'static str, ParseFailure> {
    let mut formats = [
        ("word/document.xml", ".docx"),
        ("ppt/presentation.xml", ".pptx"),
        ("xl/workbook.xml", ".xlsx"),
    ]
    .into_iter()
    .filter(|(entry, _)| {
        zip.file_names()
            .any(|name| name.eq_ignore_ascii_case(entry))
    });
    if let (Some((_, format)), None) = (formats.next(), formats.next()) {
        return Ok(format);
    }
    if zip.index_for_name("[Content_Types].xml").is_some()
        && zip.file_names().all(|name| {
            name == "[Content_Types].xml"
                || name.ends_with('/')
                || name.starts_with("_rels/")
                || name.starts_with("docProps/")
        })
    {
        return Err(CONTENT_MISSING);
    }
    Err(INVALID_OFFICE)
}

// Daily inspection shares one decompressed-byte allowance across all inspected parts.
// A partial XML part may supply complete worksheet rows, never a partial cell or chart.
pub(super) struct PartBudget {
    pub remaining: usize,
    pub deadline: Instant,
}

impl PartBudget {
    pub fn new(deadline: Instant) -> Self {
        Self {
            remaining: 32 * 1024 * 1024,
            deadline,
        }
    }

    pub fn reserve_render_time(&mut self) {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        self.deadline -= (remaining / 5).min(Duration::from_millis(500));
    }

    pub(super) fn read_index<R: Read + Seek>(
        &mut self,
        zip: &mut ZipArchive<R>,
        index: usize,
        limit: usize,
    ) -> Result<(Vec<u8>, bool), String> {
        let mut member = zip.by_index(index).map_err(|e| e.to_string())?;
        let size = usize::try_from(member.size()).unwrap_or(usize::MAX);
        let ratio_limit = member
            .compressed_size()
            .saturating_mul(512)
            .saturating_add(1024 * 1024);
        let ratio_limit = usize::try_from(ratio_limit).unwrap_or(usize::MAX);
        let allowance = self.remaining.min(limit).min(size).min(ratio_limit);
        let mut bytes = Vec::with_capacity(allowance);
        let mut chunk = [0; 16 * 1024];
        let mut read = |buffer: &mut [u8]| loop {
            match member.read(buffer) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    check_time(self.deadline).map_err(|e| e.to_string())?;
                }
                result => return result.map_err(|e| e.to_string()),
            }
        };
        while bytes.len() < allowance && Instant::now() < self.deadline {
            let len = chunk.len().min(allowance - bytes.len());
            let n = read(&mut chunk[..len])?;
            if n == 0 {
                return Err("ZIP entry ended before its declared size".into());
            }
            bytes.extend_from_slice(&chunk[..n]);
            self.remaining -= n;
        }
        if bytes.len() < size {
            return Ok((bytes, true));
        }
        // Check EOF and the checksum. A forged size must not supply usable data.
        if read(&mut chunk[..1])? != 0 {
            return Err("ZIP entry exceeds its declared size".into());
        }
        Ok((bytes, false))
    }
}

pub(super) fn member_indexes<R: Read + Seek>(
    zip: &ZipArchive<R>,
    key: fn(&str) -> String,
) -> HashMap<String, Option<usize>> {
    let mut indexes = HashMap::with_capacity(zip.len());
    for (index, name) in zip.file_names().enumerate() {
        indexes
            .entry(key(name))
            .and_modify(|entry| *entry = None)
            .or_insert(Some(index));
    }
    indexes
}

pub(super) struct IndexedParts<'a, R> {
    pub(super) zip: &'a mut ZipArchive<R>,
    pub(super) indexes: HashMap<String, Option<usize>>,
    pub budget: PartBudget,
}

impl<'a, R: Read + Seek> IndexedParts<'a, R> {
    pub fn new(zip: &'a mut ZipArchive<R>, budget: PartBudget) -> Self {
        let indexes = member_indexes(zip, str::to_ascii_lowercase);
        Self {
            zip,
            indexes,
            budget,
        }
    }

    pub fn contains(&self, name: &str) -> bool {
        self.indexes.contains_key(&name.to_ascii_lowercase())
    }

    pub fn complete(&mut self, name: &str, limit: usize) -> Option<Vec<u8>> {
        let (xml, partial) = self.read(name.trim_start_matches('/'), limit).ok()?;
        (!partial).then_some(xml)
    }

    pub fn read(&mut self, name: &str, limit: usize) -> Result<(Vec<u8>, bool), String> {
        let index = self
            .indexes
            .get(&name.to_ascii_lowercase())
            .ok_or_else(|| format!("ZIP entry {name} missing"))?
            .ok_or_else(|| format!("ZIP entry {name} has ambiguous case"))?;
        self.budget.read_index(self.zip, index, limit)
    }
}

pub(super) fn validate_xml(
    bytes: &[u8],
    deadline: Instant,
    events_left: &mut usize,
) -> Result<(), String> {
    let mut reader = quick_xml::Reader::from_reader(bytes);
    let mut open = Vec::new();
    let mut references = 0usize;
    let mut next_clock_check = 0;
    loop {
        let start = reader.buffer_position() as usize;
        if start >= next_clock_check {
            check_time(deadline).map_err(|e| e.to_string())?;
            next_clock_check = start + 16 * 1024;
        }
        let event = reader.read_event().map_err(|e| e.to_string())?;
        let end = reader.buffer_position() as usize;
        // Escaped text is split into one event per reference. The byte and
        // paragraph limits already bound text, while this budget bounds structure.
        if !matches!(
            event,
            Event::Text(_) | Event::GeneralRef(_) | Event::CData(_)
        ) {
            *events_left = events_left.checked_sub(1).ok_or("Office XML event limit")?;
        }
        if (end - start > MAX_XML_TOKEN && !matches!(event, Event::Comment(_)))
            || open.len() > MAX_XML_DEPTH
        {
            return Err("Office XML token or nesting limit".into());
        }
        let empty = matches!(&event, Event::Empty(_));
        match event {
            Event::Start(tag) | Event::Empty(tag) => {
                let local = tag.local_name();
                let name = local.as_ref();
                if matches!(
                    name,
                    b"headerReference" | b"footerReference" | b"sldId" | b"Relationship"
                ) {
                    references += 1;
                    if references > MAX_ENTRIES as usize {
                        return Err("Office XML relationship limit".into());
                    }
                }
                let limit = match name {
                    b"tr" => MAX_ROW_BYTES,
                    b"tc" | b"p" => MAX_CELL_BYTES,
                    _ => usize::MAX,
                };
                // Empty elements end at the current depth.
                if !empty {
                    open.push((start, limit));
                }
            }
            Event::End(_) => {
                let (opening, limit) = open.pop().ok_or("unexpected Office XML end tag")?;
                if end - opening > limit {
                    return Err("Office row, cell or paragraph limit".into());
                }
            }
            Event::DocType(_) => return Err("Office XML document type is unsupported".into()),
            Event::Eof if open.is_empty() => return Ok(()),
            Event::Eof => return Err("incomplete Office XML part".into()),
            _ => {}
        }
    }
}

pub(super) fn attr_value(e: &BytesStart<'_>, local_name: &[u8]) -> Result<Option<String>, String> {
    let [value] = attributes(e, [local_name], true)?;
    Ok(value.map(Cow::into_owned))
}

pub(super) fn attributes<'a, const N: usize>(
    e: &'a BytesStart<'_>,
    names: [&[u8]; N],
    local: bool,
) -> Result<[Option<Cow<'a, str>>; N], String> {
    let mut values = [const { None }; N];
    for attr in e.attributes().with_checks(false) {
        let attr = attr.map_err(|error| format!("XML attribute error: {error}"))?;
        let key = if local {
            attr.key.local_name().into_inner()
        } else {
            attr.key.as_ref()
        };
        if let Some(i) = names.iter().position(|name| *name == key) {
            if values[i].is_none() {
                values[i] = Some(
                    attr.decoded_and_normalized_value(
                        quick_xml::XmlVersion::Implicit1_0,
                        e.decoder(),
                    )
                    .map_err(|error| format!("XML attribute decode error: {error}"))?,
                );
                if values.iter().all(Option::is_some) {
                    break;
                }
            }
        }
    }
    Ok(values)
}

pub(super) fn unescape_text(event: Event<'_>) -> Result<Cow<'_, str>, String> {
    let decoded = match &event {
        Event::Text(text) => text.decode(),
        Event::CData(text) => text.decode(),
        Event::GeneralRef(reference) => reference.decode(),
        _ => unreachable!("text event"),
    }
    .map_err(|error| format!("XML text decode error: {error}"))?;
    if !matches!(event, Event::GeneralRef(_)) {
        return Ok(decoded);
    }
    quick_xml::escape::unescape(&format!("&{decoded};"))
        .map(|value| Cow::Owned(value.into_owned()))
        .map_err(|error| format!("XML reference unescape error: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_opened_zip_members_consume_the_shared_decompression_budget() {
        use std::io::{Cursor, Write};
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, bytes) in [
            ("word/media/example.bmp", 64),
            ("one.xml", 24),
            ("two.xml", 16),
        ] {
            zip.start_file(name, stored).unwrap();
            zip.write_all(&vec![b'x'; bytes]).unwrap();
        }
        let zip = zip.finish().unwrap();
        let size = zip.get_ref().len() as u64;
        let mut zip = open_package(zip, size).unwrap();
        let mut budget = PartBudget::new(Instant::now() + Duration::from_secs(5));
        budget.remaining = 32;
        let mut parts = IndexedParts::new(&mut zip, budget);
        assert_eq!(parts.read("one.xml", 32).unwrap(), (vec![b'x'; 24], false));
        assert_eq!(parts.read("two.xml", 32).unwrap(), (vec![b'x'; 8], true));
        assert_eq!(parts.budget.remaining, 0);
    }

    #[test]
    fn indexed_parts_reject_only_ambiguous_members_without_charging_them() {
        use std::io::{Cursor, Write};
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for name in ["xl/sheet.xml", "XL/Sheet.xml", "xl/other.xml"] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"ok").unwrap();
        }
        let mut zip = ZipArchive::new(zip.finish().unwrap()).unwrap();
        let mut budget = PartBudget::new(Instant::now() + Duration::from_secs(5));
        budget.remaining = 2;
        let mut parts = IndexedParts::new(&mut zip, budget);
        assert!(parts.contains("XL/SHEET.XML"));
        assert!(parts
            .read("xl/sheet.xml", 2)
            .unwrap_err()
            .contains("ambiguous"));
        assert!(parts
            .read("xl\\other.xml", 2)
            .unwrap_err()
            .contains("missing"));
        assert_eq!(parts.budget.remaining, 2);
        assert_eq!(parts.complete("/XL/OTHER.XML", 2).unwrap(), b"ok");
        assert_eq!(parts.budget.remaining, 0);
    }

    #[test]
    fn interrupted_member_reads_retry_with_the_same_byte_budget() {
        use std::io::{Cursor, Write};
        struct InterruptAt {
            bytes: Cursor<Vec<u8>>,
            offset: u64,
            remaining: Rc<Cell<u8>>,
        }
        impl Read for InterruptAt {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                if self.bytes.position() == self.offset && self.remaining.get() != 0 {
                    self.remaining.set(self.remaining.get() - 1);
                    return Err(io::ErrorKind::Interrupted.into());
                }
                self.bytes.read(out)
            }
        }
        impl Seek for InterruptAt {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                self.bytes.seek(pos)
            }
        }

        let content = b"<root/>";
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file(
            "part.xml",
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        zip.write_all(content).unwrap();
        let mut bytes = zip.finish().unwrap();
        let offset = ZipArchive::new(&mut bytes)
            .unwrap()
            .by_index(0)
            .unwrap()
            .data_start()
            .unwrap();
        let remaining = Rc::new(Cell::new(0));
        let mut zip = ZipArchive::new(InterruptAt {
            bytes,
            offset,
            remaining: remaining.clone(),
        })
        .unwrap();
        remaining.set(2);
        let mut budget = PartBudget::new(Instant::now() + Duration::from_secs(5));
        budget.remaining = content.len();
        let mut parts = IndexedParts::new(&mut zip, budget);
        assert_eq!(
            parts.read("part.xml", content.len()).unwrap(),
            (content.to_vec(), false)
        );
        assert_eq!((remaining.get(), parts.budget.remaining), (0, 0));
    }

    #[test]
    fn a_slow_read_returns_timeout_before_any_followup_io() {
        struct SlowRead {
            until: Instant,
            reads: usize,
        }
        impl Read for SlowRead {
            fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                self.reads += 1;
                std::thread::sleep(self.until.saturating_duration_since(Instant::now()));
                bytes[0] = 1;
                Ok(1)
            }
        }
        let deadline = Instant::now() + Duration::from_millis(100);
        let mut reader = CheckedReader::new(
            SlowRead {
                until: deadline,
                reads: 0,
            },
            deadline,
        );
        let mut byte = [0];
        for _ in 0..2 {
            assert_eq!(
                reader.read(&mut byte).unwrap_err().kind(),
                io::ErrorKind::TimedOut
            );
        }
        assert_eq!(reader.inner.reads, 1);
    }
}
