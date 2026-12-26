use daily_parsers::contract::{ContentUnitKind, SourceRangeUnit};
use daily_parsers::settings::TextParseProfile;
use daily_parsers::text::{
    is_attention_fact, parse_light_text, text_segments, LightTextError, LightTextWarning,
};

fn profile(bytes: usize, chars: usize) -> TextParseProfile {
    TextParseProfile {
        csv_encodings: vec!["utf-8".into(), "utf-8-sig".into(), "gb18030".into()],
        backend: "light_text_v2".into(),
        read_head_bytes: bytes as u64,
        read_tail_bytes: bytes as u64,
        max_chars: chars as u64,
        excerpt_max_chars: chars as u64,
    }
}

#[test]
fn punctuation_before_a_condition_stays_with_the_fact_and_original_span() {
    let first = format!("审批通过{}但需复核 1.25 万元。", "！？」。’".repeat(512));
    let input = format!("{first}下一步核对。\n未完成");
    assert_eq!(
        text_segments(&input, false).collect::<Vec<_>>(),
        [first.as_str(), "下一步核对。", "\n"]
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("条件.txt");
    std::fs::write(&path, &input).unwrap();
    let parsed = parse_light_text(&path, ".txt", &profile(input.len(), 4096), 16384).unwrap();
    parsed.evidence_audit.validate(&parsed.content).unwrap();
    let units = parsed.evidence_audit.content_units.unwrap();
    let n = first.chars().count() as u64;
    assert_eq!(units[1].ranges[0].unit, SourceRangeUnit::TextChar);
    assert_eq!((units[1].ranges[0].start, units[1].ranges[0].end), (0, n));
    assert_eq!(units[2].ranges[0].start, n);
    assert!(parsed
        .content
        .ends_with(&format!("{first}\n下一步核对。\n未完成")));
}

#[test]
fn csv_column_units_stay_verbatim_and_total_labels_must_end_the_first_field() {
    use ContentUnitKind::{Heading, TableHeader, TableRow, Total};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("columns.csv");
    let input = "名称,数量(吨)\n项目甲,1\n项目（类别）,金额（元）\n应付合计：,2\n小计,3\n本期总计,4\n总额,5\n合计说明,6\nsUbToTaL,7\nGrand Total,8";
    std::fs::write(&path, input).unwrap();
    let parsed = parse_light_text(&path, ".csv", &profile(input.len(), 4096), 4096).unwrap();
    assert!(parsed.content.contains("数量(吨)"));
    assert!(parsed.content.contains("项目（类别） | 金额（元）"));
    parsed.evidence_audit.validate(&parsed.content).unwrap();
    let units = parsed.evidence_audit.content_units.unwrap();
    let kinds = units.iter().map(|u| u.kind).collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            Heading,
            TableHeader,
            TableRow,
            TableHeader,
            Total,
            Total,
            Total,
            Total,
            TableRow,
            Total,
            Total
        ]
    );
    for (row, unit) in units[1..].iter().enumerate() {
        assert_eq!(unit.ranges[0].start, (row + 1) as u64);
    }
}

#[test]
fn csv_dependencies_are_charged_once_across_interleaved_units_and_headers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("units.csv");
    let input =
        "单位,万元\n项目,金额\n单位,吨\n名称,数量\nA,2\n合计,4\nB,2\n单位,千元\n名称,余额\nC,90";
    std::fs::write(&path, input).unwrap();
    let expected =
        "row 0: 单位 | 万元\nrow 2: 单位 | 吨\nheader: 名称 | 数量\nrow 4: A | 2\nrow 5: 合计 | 4";
    let cap = expected.chars().count();
    let parsed = parse_light_text(&path, ".csv", &profile(input.len(), cap), 4096).unwrap();
    assert!(parsed.truncated && parsed.warnings.is_empty());
    assert_eq!(parsed.content, expected);
    parsed.evidence_audit.validate(&parsed.content).unwrap();
    let units = parsed.evidence_audit.content_units.unwrap();
    assert_eq!(units[4].kind, ContentUnitKind::Total);
    assert_eq!(
        units
            .iter()
            .map(|unit| unit.ranges[0].start)
            .collect::<Vec<_>>(),
        [1, 3, 4, 5, 6]
    );
}

#[test]
fn csv_unit_rows_share_one_charge_and_stay_with_the_last_matching_header() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("section.csv");
    let input = "项目,金额\n金额单位,万元\n币种,人民币\n\n\"项目\",\"金额\"\n甲,100";
    std::fs::write(&path, input).unwrap();
    let expected =
        "row 1: 金额单位 | 万元\nrow 2: 币种 | 人民币\nheader: 项目 | 金额\nrow 5: 甲 | 100";
    let cap = expected.chars().count();
    for budget in [cap - 1, cap, 4096] {
        let parsed = parse_light_text(&path, ".csv", &profile(4096, budget), 4096).unwrap();
        parsed.evidence_audit.validate(&parsed.content).unwrap();
        if budget < cap {
            assert!(parsed.content.is_empty());
            assert!(parsed.truncated);
            continue;
        }
        let units = parsed.evidence_audit.content_units.unwrap();
        if budget == cap {
            assert_eq!(parsed.content, expected);
            assert!(parsed.truncated);
            assert_eq!(
                units.iter().map(|u| u.ranges[0].start).collect::<Vec<_>>(),
                [2, 3, 5, 6]
            );
        } else {
            assert!(!parsed.truncated);
            assert_eq!(units[1].kind, ContentUnitKind::Placeholder);
            assert_eq!(units[1].ranges[0].start, 1);
            assert_eq!(units[5].kind, ContentUnitKind::TableHeader);
            assert_eq!(units[5].ranges[0].start, 5);
        }
    }
}

#[test]
fn csv_blank_rows_do_not_detach_units_or_supply_facts_under_a_tight_budget() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("amounts.csv");
    let parse = |cap| parse_light_text(&path, ".csv", &profile(4096, cap), 4096).unwrap();
    let expected = "row 1: 单位 | 万元\nheader: 项目 | 金额\nrow 4: 甲 | 12";
    let cap = expected.chars().count();
    for gap in ["", "  ,\"  \""] {
        let input = format!("项目,金额\r\n单位,万元\r\n{gap}\r\n项目,金额\r\n甲,12\r\n\r\n");
        std::fs::write(&path, &input).unwrap();
        for limit in [30, cap - 1, cap] {
            let parsed = parse(limit);
            parsed.evidence_audit.validate(&parsed.content).unwrap();
            assert!(parsed.truncated && parsed.warnings.is_empty());
            if limit < cap {
                assert!(parsed.content.is_empty(), "{:?}", parsed.content);
                assert_eq!(parsed.evidence_audit.usable_chars, Some(0));
            } else {
                assert_eq!(parsed.content, expected);
                let units = parsed.evidence_audit.content_units.unwrap();
                assert_eq!(
                    units.iter().map(|u| u.ranges[0].start).collect::<Vec<_>>(),
                    [2, 4, 5]
                );
            }
        }
    }
    std::fs::write(&path, "项目,金额\n单位,万元\n甲,12\n\n名称,数量\n乙,90\n").unwrap();
    assert_eq!(parse(30).content, "header: 名称 | 数量\nrow 5: 乙 | 90");
    std::fs::write(&path, "a,b\n123456789123456789,10\n\n").unwrap();
    assert!(parse(20).content.is_empty());
    std::fs::write(&path, "a,b\nx,1\n\n123456789123456789,10\n").unwrap();
    assert_eq!(parse(33).content, "header: a | b\nrow 1: x | 1\nrow 2:");
}

#[test]
fn csv_blank_records_keep_positions_without_becoming_facts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("records.csv");
    let input = "项目,金额\r\n单位,万元\r\n ,\"  \"\r\n项目,金额\r\n甲,12\r\n\r\n";
    std::fs::write(&path, input).unwrap();
    for limit in [44, 57, 4096] {
        let parsed = parse_light_text(&path, ".csv", &profile(4096, limit), 4096).unwrap();
        let audit = &parsed.evidence_audit;
        audit.validate(&parsed.content).unwrap();
        let read = audit.read_ranges.as_ref().unwrap();
        assert_eq!(read[0].unit, SourceRangeUnit::Byte);
        assert_eq!((read[0].start, read[0].end), (0, input.len() as u64));
        assert_eq!(read.len(), 7);
        for (row, range) in (1..=6).zip(&read[1..]) {
            assert_eq!(range.unit, SourceRangeUnit::CsvRecord);
            assert_eq!((range.start, range.end), (row, row + 1));
        }
        let units = audit.content_units.as_ref().unwrap();
        let rows = |kind| {
            units
                .iter()
                .filter(|u| u.kind == kind)
                .map(|u| u.ranges[0].start)
                .collect::<Vec<_>>()
        };
        assert_eq!(rows(ContentUnitKind::Unit), [2]);
        assert_eq!(rows(ContentUnitKind::TableHeader), [4]);
        assert_eq!(rows(ContentUnitKind::TableRow), [5]);
        assert_eq!(
            audit.usable_chars,
            Some("row 4: 甲 | 12".chars().count() as u64)
        );
        let blanks: &[u64] = match limit {
            44 => &[],
            57 => &[6],
            _ => &[1, 3, 6],
        };
        assert_eq!(rows(ContentUnitKind::Placeholder), blanks);
    }
}

#[test]
fn csv_empty_header_and_repeated_headers_preserve_real_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("headers.csv");
    for (input, expected) in [
        ("\n甲,12\n", vec![]),
        ("\n项目,金额\n单位,万元\n甲,12\n", vec![2]),
        ("项目,金额\n甲,12\n\n项目,金额\n乙,20\n", vec![1, 4]),
        ("项目,金额\n单位,万元\n\n名称,数量\n甲,12\n", vec![1, 4]),
    ] {
        std::fs::write(&path, input).unwrap();
        let parsed = parse_light_text(&path, ".csv", &profile(4096, 4096), 4096).unwrap();
        parsed.evidence_audit.validate(&parsed.content).unwrap();
        assert!(parsed.content.contains("甲 | 12"));
        let units = parsed.evidence_audit.content_units.unwrap();
        if input.starts_with('\n') {
            assert!(parsed.content.contains("\nheader:\n"));
            let blank = units
                .iter()
                .find(|u| u.kind == ContentUnitKind::Placeholder)
                .unwrap();
            assert_eq!(blank.ranges[0].start, 1);
        }
        let headers: Vec<_> = units
            .iter()
            .filter(|u| u.kind == ContentUnitKind::TableHeader)
            .map(|u| u.ranges[0].start)
            .collect();
        assert_eq!(headers, expected);
    }
}

#[test]
fn csv_empty_records_preserve_read_audit_but_supply_no_content() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty.csv");
    for input in [
        "\n\n\n",
        ",,\r\n \t,\"  \"\r\n\"\",\r\n",
        "项目,金额\n单位,万元\n,\n",
    ] {
        std::fs::write(&path, input).unwrap();
        for limit in [12, 44, 57, 4096] {
            let parsed = parse_light_text(&path, ".csv", &profile(4096, limit), 4096).unwrap();
            let audit = parsed.evidence_audit;
            audit.validate(&parsed.content).unwrap();
            assert!(parsed.content.is_empty() && parsed.warnings.is_empty());
            assert_eq!(audit.usable_chars, Some(0));
            assert!(audit.content_units.unwrap().is_empty());
            let read = audit.read_ranges.unwrap();
            assert_eq!(read.len(), 4);
            assert_eq!(read[0].end, input.len() as u64);
            assert_eq!((read[3].start, read[3].end), (3, 4));
        }
    }
}

#[test]
fn csv_many_empty_records_leave_room_for_the_last_amount() {
    use daily_parsers::contract::MAX_CONTENT_UNITS;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sparse.csv");
    let blanks = MAX_CONTENT_UNITS;
    let input = format!("项目,金额\n单位,万元\n{}甲,12\n", "\n".repeat(blanks));
    std::fs::write(&path, &input).unwrap();
    let parsed = parse_light_text(
        &path,
        ".csv",
        &profile(input.len(), 16_384),
        input.len() as u64,
    )
    .unwrap();
    parsed.evidence_audit.validate(&parsed.content).unwrap();
    assert!(parsed.truncated && parsed.content.contains("单位 | 万元"));
    assert!(parsed
        .content
        .ends_with(&format!("row {}: 甲 | 12", blanks + 2)));
    let units = parsed.evidence_audit.content_units.unwrap();
    let last = units.last().unwrap();
    assert_eq!(last.kind, ContentUnitKind::TableRow);
    assert_eq!(last.ranges[0].start, blanks as u64 + 3);
    let read = parsed.evidence_audit.read_ranges.unwrap();
    assert_eq!((read[1].start, read[1].end), (1, blanks as u64 + 4));
}

#[test]
fn log_tail_never_turns_a_partial_line_into_an_affirmative_fact() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.log");
    std::fs::write(&path, "not allowed\n").unwrap();
    let parsed = parse_light_text(&path, ".log", &profile(8, 40), 4096).unwrap();
    assert!(
        parsed.truncated && parsed.content.is_empty(),
        "{:?}",
        parsed.content
    );
    assert_eq!(parsed.evidence_audit.usable_chars, Some(0));
    let input = "审批𠀀 must not approve 450\r\n复核𠀀完成\nPending";
    std::fs::write(&path, input).unwrap();
    for cut in 0..input.len() {
        let parsed =
            parse_light_text(&path, ".log", &profile(input.len() - cut, 4096), 4096).unwrap();
        parsed.evidence_audit.validate(&parsed.content).unwrap();
        assert_eq!(parsed.truncated, cut != 0);
        let mut offset = 0;
        let expected: Vec<_> = input
            .split_inclusive('\n')
            .filter_map(|line| {
                let start = offset;
                offset += line.len();
                (start >= cut).then_some(line.trim_end())
            })
            .collect();
        let chars: Vec<_> = parsed.content.chars().collect();
        let mut actual = Vec::new();
        for unit in parsed
            .evidence_audit
            .content_units
            .unwrap()
            .iter()
            .filter(|u| u.kind.is_usable())
        {
            let range = &unit.ranges[0];
            assert_eq!(range.unit, SourceRangeUnit::Byte);
            assert!(range.start >= cut as u64);
            let source = &input[range.start as usize..range.end as usize];
            assert_eq!(
                chars[unit.text_start as usize..unit.text_end as usize]
                    .iter()
                    .collect::<String>(),
                source
            );
            actual.push(source);
        }
        assert_eq!(actual, expected, "cut={cut}");
    }
}

#[test]
fn csv_gb18030_split_character_preserves_exact_bytes_and_complete_records() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gb.csv");
    let prefix = "项目,金额\r\n甲,10\r\n\"跨行\r\n";
    let input = format!("{prefix}𠀀\",20\r\n");
    let (encoded, _, errors) = encoding_rs::GB18030.encode(&input);
    assert!(!errors);
    std::fs::write(&path, &encoded).unwrap();
    let start = encoding_rs::GB18030.encode(prefix).0.len();
    for limit in start..=start + 4 {
        let parsed = parse_light_text(&path, ".csv", &profile(limit, 4096), 4096).unwrap();
        assert!(parsed.truncated && parsed.warnings.is_empty());
        assert!(parsed
            .content
            .ends_with("header: 项目 | 金额\nrow 1: 甲 | 10"));
        parsed.evidence_audit.validate(&parsed.content).unwrap();
        assert_eq!(parsed.evidence_audit.encoding.as_deref(), Some("gb18030"));
        let ranges = parsed.evidence_audit.read_ranges.unwrap();
        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges[0].unit, SourceRangeUnit::Byte);
        assert_eq!(ranges[0].end, limit as u64);
        assert_eq!(ranges[2].unit, SourceRangeUnit::CsvRecord);
        assert_eq!((ranges[2].start, ranges[2].end), (2, 3));
    }
}

#[test]
fn csv_field_limits_count_decoded_characters_including_escaped_quotes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("field.csv");
    for n in [131_071, 131_072] {
        let input = format!("项目,金额\n\"{}\"\"\",10\n甲,12\n", "中".repeat(n));
        std::fs::write(&path, &input).unwrap();
        let parsed = parse_light_text(&path, ".csv", &profile(input.len(), 256), 1 << 20).unwrap();
        parsed.evidence_audit.validate(&parsed.content).unwrap();
        if n == 131_071 {
            assert!(parsed.warnings.is_empty());
            assert!(parsed.content.ends_with("row 2: 甲 | 12"));
        } else {
            assert_eq!(parsed.warnings, [LightTextWarning::CsvPreviewFallback]);
        }
    }
}

#[test]
fn csv_record_column_and_total_field_caps_are_inclusive() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("limits.csv");
    for (records, columns) in [(16_384, 1), (2, 1024), (128, 512)] {
        let line = format!("{}1\n", "a,".repeat(columns - 1));
        let mut input = line.repeat(records);
        for over in [false, true] {
            if over {
                if columns == 1024 {
                    input.insert(0, ',');
                } else {
                    input.push_str("x\n");
                }
            }
            std::fs::write(&path, &input).unwrap();
            let parsed =
                parse_light_text(&path, ".csv", &profile(input.len(), 1024), 1 << 20).unwrap();
            parsed.evidence_audit.validate(&parsed.content).unwrap();
            if over {
                assert_eq!(parsed.warnings, [LightTextWarning::CsvPreviewFallback]);
            } else {
                assert!(parsed.warnings.is_empty());
                let ranges = parsed.evidence_audit.read_ranges.unwrap();
                assert_eq!(ranges.last().unwrap().end, records as u64 + 1);
            }
        }
    }
}

#[test]
fn attention_checks_whole_markers_and_preserves_negative_number_rules() {
    for text in [
        "数值−3",
        "－0.1",
        "合计",
        "待处理",
        "eXcePtion",
        "#Div/0!",
        "Next Step",
        "TODO",
    ] {
        assert!(is_attention_fact(text), "{text}");
    }
    for text in [
        "A-1",
        "2026-09-01",
        "A−1",
        "待确定",
        "#div/0",
        "例外",
        "unless",
    ] {
        assert!(!is_attention_fact(text), "{text}");
    }
}

#[test]
fn sampled_utf8_evidence_matches_exact_bytes_with_adjacent_or_separate_windows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.txt");
    let input = "审批𠀀。金额正常。\n".repeat(80);
    std::fs::write(&path, &input).unwrap();
    for limit in [127, 128, 129, input.len() - 2, input.len() - 1] {
        let parsed = parse_light_text(&path, ".txt", &profile(limit, 4096), 4096).unwrap();
        assert!(parsed.truncated);
        parsed.evidence_audit.validate(&parsed.content).unwrap();
        let reads = parsed.evidence_audit.read_ranges.unwrap();
        assert_eq!(reads.len(), if limit + 1 == input.len() { 2 } else { 3 });
        assert_eq!(
            reads.iter().map(|r| r.end - r.start).sum::<u64>(),
            limit as u64
        );
        let chars: Vec<char> = parsed.content.chars().collect();
        let units = parsed.evidence_audit.content_units.unwrap();
        assert!(units.len() > 1);
        for unit in units.iter().skip(1) {
            let [range] = unit.ranges.as_slice() else {
                panic!("unexpected text spans")
            };
            assert_eq!(range.unit, SourceRangeUnit::Byte);
            assert!(reads
                .iter()
                .any(|r| r.start <= range.start && r.end >= range.end));
            let value: String = chars[unit.text_start as usize..unit.text_end as usize]
                .iter()
                .collect();
            assert_eq!(value, input[range.start as usize..range.end as usize]);
        }
    }
    std::fs::write(&path, [0xef, 0xbb, 0xbf, 0x81, 0x40]).unwrap();
    assert_eq!(
        parse_light_text(&path, ".csv", &profile(100, 100), 100).unwrap_err(),
        LightTextError::DecodeFailed
    );
}
