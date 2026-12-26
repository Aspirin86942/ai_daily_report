use super::*;

#[test]
fn dense_priority_sheet_leaves_space_for_another_sheets_first_row() {
    let row = |kind| XlsxRow {
        text: "123".into(),
        kind,
        cells: vec!["123".into()],
        ranges: vec![],
        separator: None,
    };
    let totals = (0..MAX_CONTENT_UNITS)
        .map(|_| row(ContentUnitKind::Total))
        .collect();
    let input = [
        ("A".into(), totals, vec![]),
        ("B".into(), vec![row(ContentUnitKind::TableRow)], vec![]),
    ];
    let until = Instant::now() + std::time::Duration::from_secs(5);
    let choices = select_rows(&input, 60000, until, &mut false);
    assert!(choices[0].rows[0].selected);
    assert!(choices[1].rows[0].selected);
    // 标题和两张表的表名也占用证据单元。
    assert_eq!(
        choices
            .iter()
            .flat_map(|s| &s.rows)
            .filter(|r| r.selected)
            .count(),
        MAX_CONTENT_UNITS - 3
    );
}

#[test]
fn a_second_section_is_not_a_second_turn_for_the_same_sheet() {
    let section = |name: &str, value: &str| {
        let row = XlsxRow {
            text: value.into(),
            kind: ContentUnitKind::TableRow,
            cells: vec![value.into()],
            ranges: vec![],
            separator: None,
        };
        (name.to_owned(), vec![row], vec![])
    };
    let input = [
        section("A", "101"),
        section("A", "102"),
        section("B", "303"),
    ];
    let budget = "A\n101\nB\n303\n".len();
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    let choices = select_rows(&input, budget, deadline, &mut false);
    let kept: Vec<_> = choices
        .iter()
        .filter(|s| s.covered != 0)
        .map(|s| s.heading)
        .collect();
    assert_eq!(kept, ["A", "B"]);
}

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
fn bare_total_labels_yield_to_total_rows_with_content() {
    let priority = |label: &str, value: &str| {
        let row = XlsxRow {
            kind: ContentUnitKind::Total,
            text: label.into(),
            cells: vec![label.into(), value.into()],
            ranges: vec![],
            separator: None,
        };
        SheetSelection::new("Sheet", [&row].into_iter(), &[]).rows[0].priority()
    };
    for label in ["合计", "小计", "总计", "总额", "ToTal"] {
        assert_eq!(priority(label, ""), 3);
        assert_eq!(priority(label, "20"), 2);
    }
    assert_eq!(priority("本期合计说明", ""), 2);
    assert_eq!(priority(" total ", ""), 2);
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
