use super::*;

#[test]
fn distinguishes_downloaded_cloud_files_from_links_and_placeholders() {
    assert_eq!(classify(0x20, 0), EntryAccess::Local);
    for variant in 0..=15 {
        let tag = 0x9000001A | (variant << 12);
        assert_eq!(classify(0x80430, tag), EntryAccess::LocalCloud);
        for recall in [0x1000, 0x40000, 0x400000] {
            assert_eq!(classify(0x400 | recall, tag), EntryAccess::CloudUnavailable);
        }
    }
    assert_eq!(classify(0x400, 0xA000000C), EntryAccess::Link);
    assert_eq!(classify(0x400, 0xA0000003), EntryAccess::Link);
    assert_eq!(classify(0x400, 0x81234567), EntryAccess::UnknownReparse);
    // A recall flag alone must not turn a junction or an unknown tag into a download.
    assert_eq!(classify(0x401400, 0xA0000003), EntryAccess::Link);
    assert_eq!(classify(0x401400, 0x81234567), EntryAccess::UnknownReparse);
    assert_eq!(classify(0x400020, 0), EntryAccess::CloudUnavailable);
    assert_eq!(classify(0x80020, 0), EntryAccess::LocalCloud);
    assert_eq!(classify(0x480020, 0), EntryAccess::CloudUnavailable);
    assert_eq!(classify(0x80420, 0xa000000c), EntryAccess::Link);
}
