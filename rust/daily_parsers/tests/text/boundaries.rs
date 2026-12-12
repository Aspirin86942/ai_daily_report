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
