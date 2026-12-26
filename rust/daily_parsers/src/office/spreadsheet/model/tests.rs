use super::*;

#[test]
fn spreadsheet_totals_allow_chinese_infixes_but_only_exact_english_total() {
    for word in ["合计", "小计", "总计", "总额"] {
        assert!(total(&format!("本期{word}说明")));
    }
    assert!(total(" tOTal "));
    for label in ["subtotal", "Grand Total", "total:", ""] {
        assert!(!total(label));
    }
    for label in [" 金额 (元) ", "实际金额（万元）", " Amount(USD)"] {
        assert!(amount_header(label));
    }
    assert!(!amount_header("（金额）"));
}

#[test]
fn discarding_a_pending_note_reopens_the_sample_for_a_total() {
    let mut sheet = SheetSample::new("金额", 2);
    for (number, value) in [(1, "12"), (2, "异常"), (3, "单位：元"), (4, "合计")] {
        sheet.observe(number, vec![(1, value)], false, false);
    }
    assert!(!sheet.rows.contains_key(&(3, 4)));
    sheet.gap(3);
    sheet.observe(5, vec![(1, "合计")], false, false);
    assert!(sheet.rows.contains_key(&(3, 5)));
    assert!(sheet.rows.contains_key(&(4, 2)));
}

#[test]
fn sheet_sampling_rejection_keeps_room_for_later_exceptions() {
    let n = if cfg!(debug_assertions) { 64 } else { 5_000 };
    let mut sheet = SheetSample::new("业务", 2 * n);
    for (group, value) in ["12", "异常", "单位：元"].iter().enumerate() {
        for i in 1..=n {
            sheet.observe((group * n + i) as u64, vec![(1, *value)], false, false);
        }
    }
    assert_eq!(sheet.pending.len(), n);
    let started = Instant::now();
    for i in 1..=n {
        sheet.observe((3 * n + i) as u64, vec![(1, "合计")], false, false);
    }
    eprintln!("rejected totals: {n}, elapsed: {:?}", started.elapsed());
    assert_eq!(sheet.pending.len(), n);
    assert_eq!(sheet.rows.len(), 2 * n);
    sheet.observe((4 * n + 1) as u64, vec![(1, "逾期")], false, false);
    assert!(sheet.pending.is_empty());
    assert!(!sheet.rows.contains_key(&(4, (n + 1) as u64)));
    assert!(sheet.rows.contains_key(&(4, (4 * n + 1) as u64)));
}
