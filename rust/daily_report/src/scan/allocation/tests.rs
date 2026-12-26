use super::*;
use daily_parsers::contract::ContentUnitKind::*;

// 记录源单元下标，避免正文相同时漏掉错误的跨页引用。
type Group = (Rank, Vec<usize>, Vec<usize>);

fn groups(
    extension: &str,
    units: &[(ContentUnitKind, &str, Option<u64>)],
    constrained: bool,
) -> Vec<Group> {
    let windows = [(0, "head"), (200, "middle"), (400, "tail")].map(|(start, label)| {
        SourceRange::new(
            SourceRangeUnit::Byte,
            start,
            start + 100,
            Some(label.into()),
        )
    });
    let audit = ParsedContentAudit {
        read_ranges: Some(windows.into()),
        ..ParsedContentAudit::default()
    };
    let item = ExcerptInput {
        relative_path: "test",
        file_identity: "id",
        extension,
        content: "",
        content_chars: 0,
        evidence_audit: Some(&audit),
        size_bytes: 500,
        truncated: true,
    };
    let parts: Vec<_> = units
        .iter()
        .enumerate()
        .map(|(source_index, &(kind, text, offset))| Piece {
            source_index,
            text,
            kind,
            chars: text.chars().count(),
            ranges: offset
                .into_iter()
                .map(|start| SourceRange::new(SourceRangeUnit::Byte, start, start + 1, None))
                .collect::<Vec<_>>()
                .into(),
        })
        .collect();
    let indices = |pieces: Vec<&Piece>| pieces.iter().map(|p| p.source_index).collect();
    bundles(&item, &parts, constrained)
        .into_iter()
        .map(|block| (block.rank, indices(block.context), indices(block.facts)))
        .collect()
}

#[test]
fn heading_qualifications_follow_descendants_but_not_other_samples_or_siblings() {
    let units = [
        (Heading, "Text preview\n", None),
        (Heading, "# 未确认", Some(0)),
        (Heading, "## 子节", Some(1)),
        (Text, "正文", Some(2)),
        (Placeholder, "断点", Some(200)),
        (Text, "正文", None),
        (Heading, "# 未确认", Some(202)),
        (Heading, "# 同级", Some(203)),
        (Text, "正文", None),
        (Text, "尾段", Some(400)),
    ];
    assert_eq!(
        groups(".md", &units, false),
        [
            (Rank::Qualifier, vec![1, 2], vec![3]),
            (Rank::Prose, vec![], vec![5]),
            (Rank::Prose, vec![7], vec![8]),
            (Rank::Prose, vec![], vec![9])
        ]
    );
}

#[test]
fn only_new_units_cross_header_changes_and_prose_ends_the_table() {
    let units = [
        (Heading, "表", None),
        (Unit, "元", None),
        (TableHeader, "A", None),
        (TableHeader, "B", None),
        (TableRow, "1", None),
        (TableRow, "2", None),
        (TableHeader, "C", None),
        (TableRow, "3", None),
        (Unit, "万元", None),
        (Unit, "吨", None),
        (TableHeader, "D", None),
        (Total, "4", None),
        (Paragraph, "说明", None),
        (TableRow, "5", None),
    ];
    assert_eq!(
        groups(".csv", &units, false),
        [
            (Rank::Quantitative, vec![0, 1, 2, 3], vec![4, 5]),
            (Rank::Quantitative, vec![0, 6], vec![7]),
            (Rank::Total, vec![0, 8, 9, 10], vec![11]),
            (Rank::Prose, vec![0], vec![12]),
            (Rank::Quantitative, vec![0], vec![13])
        ]
    );
}

#[test]
fn text_rows_are_independently_citable_and_budgeted_facts_keep_their_context() {
    let units = [
        (Heading, "# 数据", Some(0)),
        (TableRow, "甲", Some(1)),
        (TableRow, "乙", Some(2)),
        (Text, "数字 1", Some(3)),
        (Heading, "# 后段", Some(4)),
        (Text, "说明", Some(5)),
        (Text, "数字 1", Some(6)),
        (Text, "结束", Some(7)),
    ];
    assert_eq!(
        groups(".txt", &units, false),
        [
            (Rank::Detail, vec![0], vec![1]),
            (Rank::Detail, vec![0], vec![2]),
            (Rank::Detail, vec![0], vec![3]),
            (Rank::Prose, vec![4], vec![5]),
            (Rank::Detail, vec![4], vec![6]),
            (Rank::Prose, vec![4], vec![7])
        ]
    );
    assert_eq!(
        groups(".txt", &units, true),
        [
            (Rank::Anchor, vec![0], vec![1]),
            (Rank::Anchor, vec![4], vec![5]),
            (Rank::Anchor, vec![4], vec![7]),
            (Rank::Detail, vec![0], vec![2]),
            (Rank::Detail, vec![0], vec![3]),
            (Rank::Detail, vec![4], vec![6])
        ]
    );
}

#[test]
fn constrained_order_interleaves_quantities_and_qualifications_before_detail() {
    let units = [
        (Paragraph, "前言", None),
        (Text, "必须", None),
        (TableRow, "1", None),
        (Text, "异常", None),
        (Text, "说明 2", None),
        (Total, "3", None),
        (TableRow, "4", None),
        (Text, "待确认", None),
        (Text, "末段", None),
    ];
    let order: Vec<_> = groups(".csv", &units, true)
        .into_iter()
        .flat_map(|(_, _, facts)| facts)
        .collect();
    assert_eq!(order, [5, 3, 8, 2, 1, 6, 7, 4, 0]);
}

#[test]
fn full_prose_respects_serialized_audit_bytes_without_losing_boundaries() {
    use daily_parsers::contract::{ContentUnit, MAX_AUDIT_BYTES};
    let text = format!(
        "{}{}{}尾",
        "前".repeat(10_000),
        "项。".repeat(2_001),
        format!("{}。", "字".repeat(300)).repeat(2)
    );
    let end = 10_000 + 2 * 2_001;
    let page_end = text.chars().count() as u64 - 1;
    let page = SourceRange::new(SourceRangeUnit::PdfPage, 9, 10, Some("附注📄".into()));
    let unit = |id: &str, kind, start, end| ContentUnit {
        unit_id: id.into(),
        kind,
        text_start: start,
        text_end: end,
        ranges: vec![SourceRange::new(
            SourceRangeUnit::TextChar,
            start + 50_000,
            end + 50_000,
            None,
        )],
    };
    let mut input = ParsedContentAudit {
        content_units: Some(vec![
            unit("s1", Heading, 0, 10_000),
            unit("body", Paragraph, 10_000, end),
            ContentUnit {
                ranges: vec![page.clone()],
                ..unit("page", Paragraph, end, page_end)
            },
            unit("s7", TableRow, page_end, page_end + 1),
        ]),
        read_ranges: Some(
            (0..8_000)
                .map(|i| SourceRange::new(SourceRangeUnit::Byte, i, i + 1, Some(String::new())))
                .collect(),
        ),
        ..ParsedContentAudit::default()
    };
    let split = |audit: &ParsedContentAudit| {
        let item = ExcerptInput {
            relative_path: "sample.docx",
            file_identity: "file",
            extension: ".docx",
            content: &text,
            content_chars: text.chars().count(),
            evidence_audit: Some(audit),
            size_bytes: text.len() as u64,
            truncated: false,
        };
        let mut result = audit.clone();
        let starts = full_unit_starts(&mut result, &pieces(&item, false), false);
        (result, starts)
    };
    // 完整布局、末尾撤销一次、跨两个原始段落撤销三次。各位置位数不变，
    // 正好省下被移除的单元和一个逗号，额外一字节必须再合并一次。
    let (full, starts) = split(&input);
    assert_eq!(starts, [0, 1, 2002, 2004, 2005]);
    let full_units = full.content_units.as_ref().unwrap();
    let cost = |i: usize| serde_json::to_vec(&full_units[i]).unwrap().len() + 1;
    let headroom = MAX_AUDIT_BYTES - serde_json::to_vec(&full).unwrap().len();
    for (excess, expected) in [
        (0, [0, 1, 2002, 2004, 2005]),
        (1, [0, 1, 2002, 2003, 2004]),
        (cost(2003) + cost(2001) + 1, [0, 1, 2000, 2001, 2002]),
    ] {
        let padding = headroom + excess;
        let ranges = input.read_ranges.as_mut().unwrap();
        let count = ranges.len();
        for (index, range) in ranges.iter_mut().enumerate() {
            range.label = Some("x".repeat(padding / count + usize::from(index < padding % count)));
        }
        input.validate(&text).unwrap();
        let (result, starts) = split(&input);
        result.validate(&text).unwrap();
        let units = result.content_units.as_ref().unwrap();
        assert_eq!(starts, expected);
        assert_eq!(result.read_ranges, input.read_ranges);
        assert_eq!(units[0].unit_id, "s1");
        assert_eq!(units[1].unit_id, "body");
        assert_eq!(units[2].unit_id, "s2");
        assert_eq!(units[starts[2]].unit_id, "page");
        assert_eq!(units[starts[3]].unit_id, "s7");
        assert_eq!(units[starts[3] - 1].text_end, page_end);
        assert_eq!(units[starts[2] - 1].text_end, end);
        assert!(units
            .windows(2)
            .all(|pair| pair[0].text_end == pair[1].text_start));
        for part in &units[..starts[2]] {
            assert_eq!(
                (part.ranges[0].start, part.ranges[0].end),
                (part.text_start + 50_000, part.text_end + 50_000)
            );
        }
        for part in &units[starts[2]..starts[3]] {
            assert_eq!(part.ranges, std::slice::from_ref(&page));
        }
        assert_eq!(units[starts[3]], full_units[2004]);
        if excess == 0 {
            assert_eq!(serde_json::to_vec(&result).unwrap().len(), MAX_AUDIT_BYTES);
            assert_eq!(result.content_units, full.content_units);
        }
    }
}
