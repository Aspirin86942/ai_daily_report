use super::*;
#[test]
fn sampled_pages_are_bounded_distinct_and_include_the_last_page() {
    for count in 1..35 {
        for limit in 1..12 {
            let pages = pdf_sample_pages(count, limit, "pdf_text_presence_v2");
            assert_eq!(pages.len(), count.min(limit) as usize);
            assert_eq!(pages.iter().collect::<HashSet<_>>().len(), pages.len());
            assert_eq!(pages[0], 1);
            if count > 2 && limit >= 3 {
                assert_eq!(pages[2], count);
            }
        }
    }
    assert_eq!(
        pdf_sample_pages(8, 5, "pdf_text_presence_v2"),
        vec![1, 2, 8, 3, 5]
    );
    assert_eq!(
        pdf_sample_pages(6, 6, "pdf_text_presence_v2"),
        [1, 2, 6, 3, 4, 5]
    );
    let pages = pdf_sample_pages(u64::MAX, 6, "pdf_text_presence_v2");
    assert_eq!(pages, [1, 2, u64::MAX, 1 << 62, 1 << 63, (3u64 << 62) - 1]);
}
