use super::gb18030_profile;
use daily_parsers::contract::{ContentUnitKind, SourceRangeUnit};
use daily_parsers::text::{parse_light_text, ParsedLightText};

fn parse_table(input: &str) -> ParsedLightText {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("table.txt");
    std::fs::write(&path, input).unwrap();
    let parsed = parse_light_text(&path, ".txt", &gb18030_profile(4096, 4096), 4096).unwrap();
    parsed.evidence_audit.validate(&parsed.content).unwrap();
    parsed
}

#[test]
fn continued_tables_only_inherit_units_across_matching_adjacent_pages() {
    for (gap, header, local, columns, expected) in [
        ("", "甲", "", "名称\t金额", "单位：万元\n"),
        ("", "乙", "", "名称\t金额", ""),
        ("", "甲", "", "名称\t数量", ""),
        ("另有事项\n", "甲", "", "名称\t金额", ""),
        ("\x0c", "甲", "", "名称\t金额", ""),
        ("", "甲", "单位：元\n", "名称\t金额", "单位：元\n"),
    ] {
        let input = format!("页眉：甲\n单位：万元\n名称\t金额\nA\t1\n{gap}\x0c页眉：{header}\n{local}{columns}\nB\t2");
        let parsed = parse_table(&input);
        let units = parsed.evidence_audit.content_units.unwrap();
        let tables = units
            .iter()
            .filter(|u| u.kind == ContentUnitKind::TableRow)
            .collect::<Vec<_>>();
        assert_eq!(tables.len(), 2, "{input:?}");
        let row = tables[1];
        let header_start = input.rfind(columns).unwrap();
        assert_eq!(
            row.ranges[row.ranges.len() - 2].start,
            input[..header_start].chars().count() as u64,
            "second page must keep its own header even when both are identical"
        );
        let text = parsed
            .content
            .chars()
            .skip(row.text_start as usize)
            .take((row.text_end - row.text_start) as usize)
            .collect::<String>();
        assert_eq!(text, format!("{expected}{columns}\nB\t2"), "{input:?}");
        let original = row
            .ranges
            .iter()
            .map(|r| {
                assert_eq!(r.unit, SourceRangeUnit::TextChar);
                input
                    .chars()
                    .skip(r.start as usize)
                    .take((r.end - r.start) as usize)
                    .collect::<String>()
            })
            .collect::<Vec<_>>();
        assert_eq!(original.join("\n"), text);
    }
}

#[test]
fn table_groups_split_at_priority_changes_and_after_the_exact_character_limit() {
    let header = "名称\t金额";
    for (rows, expected) in [
        ("甲\t1\n异常\t2\n乙\t3".to_owned(), vec![2, 2, 2]),
        // 含表头和分隔符，前两行合计刚好 512 个字符。
        (
            format!("甲\t{}\n乙\t2\n丙\t3", "字".repeat(499)),
            vec![3, 2],
        ),
        (
            format!("甲\t{}\n乙\t2\n丙\t3", "字".repeat(500)),
            vec![2, 3],
        ),
        // 超过分组大小的单行仍是一个完整候选，由总预算决定能否保留。
        (format!("甲\t{}\n乙\t2", "字".repeat(513)), vec![2, 2]),
    ] {
        let parsed = parse_table(&format!("{header}\n{rows}"));
        assert!(!parsed.truncated);
        let units = parsed.evidence_audit.content_units.unwrap();
        let groups = units
            .iter()
            .filter(|u| u.kind == ContentUnitKind::TableRow)
            .map(|u| {
                assert_eq!(u.ranges[0].start, 0);
                assert_eq!(u.ranges[0].end, header.chars().count() as u64);
                u.ranges.len()
            })
            .collect::<Vec<_>>();
        assert_eq!(groups, expected);
    }
}

#[test]
fn repeated_page_headers_and_short_table_rows_respect_source_range_capacity() {
    use daily_parsers::contract::MAX_RANGES_PER_UNIT;
    let page = "页眉：甲\nX";
    let input = vec![page; MAX_RANGES_PER_UNIT + 1].join("\x0c");
    let parsed = parse_table(&input);
    let units = parsed.evidence_audit.content_units.unwrap();
    let stride = page.chars().count() as u64 + 1;
    let headers = units
        .iter()
        .filter(|u| u.ranges.first().is_some_and(|r| r.start % stride == 0))
        .collect::<Vec<_>>();
    assert_eq!(
        headers.iter().map(|u| u.ranges.len()).collect::<Vec<_>>(),
        [MAX_RANGES_PER_UNIT, 1]
    );
    for (i, r) in headers.iter().flat_map(|u| &u.ranges).enumerate() {
        assert_eq!(r.start, i as u64 * stride);
        assert_eq!(r.end, r.start + "页眉：甲".chars().count() as u64);
    }

    let input = format!("名称\t金额\n{}", "X\t\n".repeat(MAX_RANGES_PER_UNIT + 1));
    let parsed = parse_table(&input);
    let units = parsed.evidence_audit.content_units.unwrap();
    let groups = units
        .iter()
        .filter(|u| u.kind == ContentUnitKind::TableRow)
        .map(|u| u.ranges.len())
        .collect::<Vec<_>>();
    assert_eq!(groups, [MAX_RANGES_PER_UNIT, 3]);
}

#[test]
fn page_headers_with_units_keep_their_own_ranges_in_each_table() {
    let page = "页眉：项目甲（单位：元）\n名称\t金额\n乙\t2";
    let input = format!("{page}\x0c{page}");
    let parsed = parse_table(&input);
    let units = parsed.evidence_audit.content_units.unwrap();
    let tables = units
        .iter()
        .filter(|u| u.kind == ContentUnitKind::TableRow)
        .collect::<Vec<_>>();
    assert_eq!(tables.len(), 2);
    for (i, table) in tables.into_iter().enumerate() {
        let start = i as u64 * (page.chars().count() as u64 + 1);
        assert_eq!(table.ranges.len(), 3);
        assert_eq!(table.ranges[0].start, start);
        assert_eq!(table.ranges[2].end, start + page.chars().count() as u64);
    }
}

#[test]
fn tabular_text_recognizes_a_unit_qualified_column_and_keeps_both_ranges() {
    let parsed = parse_table("编号\t金额（元）\r\n乙\t42");
    assert!(parsed.content.ends_with("编号\t金额（元）\n乙\t42"));
    let row = parsed.evidence_audit.content_units.unwrap().pop().unwrap();
    assert_eq!(row.kind, ContentUnitKind::TableRow);
    let ranges: Vec<_> = row
        .ranges
        .iter()
        .map(|r| (r.unit, r.start, r.end))
        .collect();
    assert_eq!(
        ranges,
        [
            (SourceRangeUnit::TextChar, 0, 8),
            (SourceRangeUnit::TextChar, 10, 14),
        ]
    );
}

#[test]
fn text_table_preserves_its_trailing_empty_column_and_original_offsets() {
    let input = "项目\t金额\t备注\r\n乙\t42\t\r\n";
    let table = "项目\t金额\t备注\n乙\t42\t";
    let parsed = parse_table(input);
    assert_eq!(
        parsed.content,
        format!("Text preview\nexcerpt_source: head\nread_window_truncated: false\n{table}")
    );
    assert!(!parsed.truncated);
    let audit = parsed.evidence_audit;
    assert_eq!(audit.encoding.as_deref(), Some("utf-8"));
    assert_eq!(audit.usable_chars, Some(table.chars().count() as u64));
    let row = audit.content_units.unwrap().pop().unwrap();
    let ranges: Vec<_> = row
        .ranges
        .iter()
        .map(|r| (r.unit, r.start, r.end))
        .collect();
    assert_eq!(
        ranges,
        [
            (SourceRangeUnit::TextChar, 0, 8),
            (SourceRangeUnit::TextChar, 10, 15)
        ]
    );
}
