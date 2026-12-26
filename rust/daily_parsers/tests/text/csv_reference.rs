use daily_parsers::contract::{ContentUnitKind, SourceRangeUnit};
use daily_parsers::settings::{default_csv_encodings, TextParseProfile};
use daily_parsers::text::{parse_light_text, LightTextError};
use std::fs;

fn profile(max_chars: u64) -> TextParseProfile {
    TextParseProfile {
        csv_encodings: default_csv_encodings(),
        backend: "light_text_v2".into(),
        read_head_bytes: 4096,
        read_tail_bytes: 4096,
        max_chars,
        excerpt_max_chars: 4096,
    }
}

#[test]
fn blank_records_yield_to_values_only_when_csv_is_clipped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("blank.csv");
    let parse = |limit| parse_light_text(&path, ".csv", &profile(limit), 4096).unwrap();
    for (input, expected, numbers) in [
        ("a,b\nx,1\n\n", "header: a | b\nrow 1: x | 1", &[1, 2][..]),
        (
            "a,b\n\nx,1\ny,2\n",
            "header: a | b\nrow 2: x | 1\nrow 3: y | 2",
            &[1, 3, 4],
        ),
        (
            "a,b\r\nx,1\r\n,10\r\n \t,\"  \"\r\n",
            "header: a | b\nrow 2:  | 10",
            &[1, 3],
        ),
        (
            "a,b\n,单位,万元\n\nx,1\n\n",
            "header: a | b\nrow 1:  | 单位 | 万元\nrow 3: x | 1",
            &[1, 2, 4],
        ),
    ] {
        fs::write(&path, input).unwrap();
        let parsed = parse(expected.chars().count() as u64);
        assert_eq!(parsed.content, expected);
        assert!(parsed.truncated && parsed.warnings.is_empty());
        parsed.evidence_audit.validate(&parsed.content).unwrap();
        let units = parsed.evidence_audit.content_units.unwrap();
        assert_eq!(
            units.iter().map(|u| u.ranges[0].start).collect::<Vec<_>>(),
            numbers
        );
    }
    fs::write(&path, "a,b\n\nx,1\n\n").unwrap();
    let full = parse(4096);
    assert_eq!(full.content, "CSV preview\nexcerpt_source: head\ntruncated: false\nheader: a | b\nrow 1:\nrow 2: x | 1\nrow 3:");
    assert!(!full.truncated && full.warnings.is_empty());
    full.evidence_audit.validate(&full.content).unwrap();
}

#[test]
fn daily_csv_matches_rust_csv_values_record_positions_and_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("records.csv");
    let input = "项目,备注,金额（元）\r\nA,,1234.56\r\n\"B,B\",\"第一行\r\n第二行\",-8.20\r\nC,\"他说\"\"已核对\"\"\",0\r\nD,,\r\nE,下一步,9\r\n合计,,1235.36";
    fs::write(&path, input).unwrap();
    let parsed = parse_light_text(&path, ".csv", &profile(4096), 4096).unwrap();
    parsed.evidence_audit.validate(&parsed.content).unwrap();
    assert!(!parsed.truncated);
    assert!(parsed.warnings.is_empty());
    let chars: Vec<_> = parsed.content.chars().collect();
    let units: Vec<_> = parsed
        .evidence_audit
        .content_units
        .unwrap()
        .into_iter()
        .filter(|unit| unit.kind != ContentUnitKind::Heading)
        .collect();
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .from_reader(input.as_bytes());
    let reference: Vec<_> = reader.records().collect::<Result<_, _>>().unwrap();
    assert_eq!(units.len(), reference.len());
    for (unit, record) in units.iter().zip(reference) {
        let number = record.position().unwrap().record();
        let prefix = if number == 0 {
            "header: ".into()
        } else {
            format!("row {number}: ")
        };
        let expected = prefix + &record.iter().collect::<Vec<_>>().join(" | ");
        let actual: String = chars[unit.text_start as usize..unit.text_end as usize]
            .iter()
            .collect();
        assert_eq!(actual, expected.trim_end());
        assert_eq!(unit.ranges.len(), 1);
        let range = &unit.ranges[0];
        assert_eq!(
            (range.unit, range.start, range.end),
            (SourceRangeUnit::CsvRecord, number + 1, number + 2)
        );
    }
    assert_eq!(units.last().unwrap().kind, ContentUnitKind::Total);
}

#[test]
fn utf8_and_gb18030_csv_keep_exact_preview_bytes_and_source_offsets() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("encoded.csv");
    let utf8 = "项目,状态\r\n日报,通过\r\n".as_bytes();
    let gb18030 =
        b"\xcf\xee\xc4\xbf,\xd7\xb4\xcc\xac\r\n\xc8\xd5\xb1\xa8,\xcd\xa8\xb9\xfd\r\n".as_slice();
    let expected = "CSV preview\nexcerpt_source: head\ntruncated: false\nheader: 项目 | 状态\nrow 1: 日报 | 通过";
    for (encoding, bytes) in [("utf-8", utf8), ("gb18030", gb18030)] {
        fs::write(&path, bytes).unwrap();
        if encoding == "gb18030" {
            assert_eq!(
                parse_light_text(&path, ".csv", &profile(4096), 4096),
                Err(LightTextError::DecodeFailed)
            );
        }
        let parsed =
            parse_light_text(&path, ".csv", &super::gb18030_profile(4096, 4096), 4096).unwrap();
        assert_eq!(parsed.content.as_bytes(), expected.as_bytes());
        assert_eq!(parsed.evidence_audit.encoding.as_deref(), Some(encoding));
        assert!(parsed
            .evidence_audit
            .read_ranges
            .unwrap()
            .iter()
            .any(|range| {
                range.unit == SourceRangeUnit::Byte
                    && range.start == 0
                    && range.end == bytes.len() as u64
            }));
        assert!(!parsed.truncated);
    }
}
