use super::gb18030_profile;
use daily_parsers::contract::SourceRangeUnit;
use daily_parsers::text::{parse_light_text, LightTextWarning};
use std::fs;

#[test]
fn exact_json_preview_keeps_original_number_lexemes_and_metadata() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("numbers.json");
    let integer = "8".repeat(350);
    let object = format!(r#"{{"阶段":"待确认","zero":-0,"scientific":1.2E+500,"long":{integer}}}"#);
    let array = format!(r#"["资料",-0,1.2e+500,{integer}]"#);
    let cases = [
        ("90071992547409931234567890", "top_level_type: int"),
        (integer.as_str(), "top_level_type: int"),
        ("-0", "top_level_type: int"),
        ("-0.0", "top_level_type: float"),
        ("1.2E+500", "top_level_type: float"),
        ("3.50e-010", "top_level_type: float"),
        ("-Infinity", "top_level_type: float"),
        ("\"NaN\"", "top_level_type: str"),
        (
            object.as_str(),
            "top_level_keys: long, scientific, zero, 阶段",
        ),
        (array.as_str(), "top_level_type: list\ntop_level_items: 4"),
    ];
    for (input, detail) in cases {
        fs::write(&path, input).unwrap();
        let parsed = parse_light_text(&path, ".json", &gb18030_profile(4096, 4096), 4096).unwrap();
        let title = if input.starts_with('{') {
            "JSON object preview"
        } else {
            "JSON preview"
        };
        let expected =
            format!("{title}\nexcerpt_source: head\ntruncated: false\n{detail}\n\n{input}");
        assert_eq!(parsed.content.as_bytes(), expected.as_bytes(), "{input}");
        assert!(parsed.warnings.is_empty(), "{input}");
        assert!(!parsed.truncated);
        let ranges = parsed.evidence_audit.read_ranges.unwrap();
        assert_eq!(ranges.len(), 1);
        assert_eq!(
            (ranges[0].unit, ranges[0].start, ranges[0].end),
            (SourceRangeUnit::Byte, 0, input.len() as u64)
        );
    }
}

#[test]
fn malformed_json_with_large_numbers_keeps_the_original_fallback() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("invalid.json");
    for input in ["01", "1e+", r#"{"n":1e500,"broken":"\ud800"}"#] {
        fs::write(&path, input).unwrap();
        let parsed = parse_light_text(&path, ".json", &gb18030_profile(4096, 4096), 4096).unwrap();
        let expected = format!(
            "JSON preview\nexcerpt_source: head\ntruncated: false\nwarning: JSON_PREVIEW_FALLBACK\n\n{input}"
        );
        assert_eq!(parsed.content.as_bytes(), expected.as_bytes(), "{input}");
        assert_eq!(parsed.warnings, [LightTextWarning::JsonPreviewFallback]);
    }
}
