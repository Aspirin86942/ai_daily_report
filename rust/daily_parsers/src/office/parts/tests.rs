use super::*;

#[test]
fn only_opened_zip_members_consume_the_shared_decompression_budget() {
    use std::io::{Cursor, Write};
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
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
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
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
