use super::strip_verbatim_prefix;

#[test]
fn bounded_read_handles_the_largest_byte_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input");
    std::fs::write(&path, b"test").unwrap();
    let read = |bytes| super::read_bounded_bytes(&path, bytes, "REDIRECT", "LIMIT");
    assert_eq!(read(u64::MAX).unwrap(), b"test");
    assert_eq!(read(4).unwrap(), b"test");
    assert_eq!(read(3).unwrap_err().code, "LIMIT");
}

#[test]
fn strip_verbatim_prefix_handles_local_unc_and_plain_paths() {
    assert_eq!(
        strip_verbatim_prefix(r"\\?\C:\work\a.txt"),
        r"C:\work\a.txt"
    );
    assert_eq!(
        strip_verbatim_prefix(r"\\?\UNC\server\share\a.txt"),
        r"\\server\share\a.txt"
    );
    assert_eq!(strip_verbatim_prefix(r"C:\work\a.txt"), r"C:\work\a.txt");
}
