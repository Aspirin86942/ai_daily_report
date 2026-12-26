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
