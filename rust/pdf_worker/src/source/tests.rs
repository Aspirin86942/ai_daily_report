use super::*;
use std::time::Duration;

#[test]
fn inspection_has_its_own_budget_until_extraction() {
    let started = Instant::now();
    let reading = ReadState::new(started + Duration::from_secs(30), Some(started));
    assert!(matches!(reading.check(), Err(PdfError::Timeout)));
    reading.finish_inspection();
    assert!(reading.check().is_ok());
}

#[test]
fn short_reads_fail_native_callbacks_and_end_hash_reads_normally() {
    use std::io::Write;
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"pdf").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    for full_read in [true, false] {
        file.rewind().unwrap();
        let state = ReadState::new(deadline, None);
        let mut bytes = [0; 8];
        assert_eq!(state.input(&file, full_read).read(&mut bytes).unwrap(), 3);
        assert_eq!(&bytes[..3], b"pdf");
        assert_eq!(matches!(state.check(), Err(PdfError::SourceIo)), full_read);
    }
}
