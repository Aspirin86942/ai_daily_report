use super::*;

fn excerpt(
    total: u64,
    numbers: &[u64],
    max_chars: usize,
    load: impl FnMut(u64) -> Result<String, PdfError>,
) -> (String, Vec<u64>, bool) {
    let mut builder = AuditTextBuilder::new(max_chars as u64, "pdf");
    let partial = extract(total, numbers, max_chars, &mut builder, load).unwrap();
    let (content, audit, truncated) = builder.finish();
    assert!(
        !truncated,
        "selected lines must fit the audit budget in these fixtures"
    );
    let sources = audit
        .content_units
        .unwrap()
        .into_iter()
        .map(|unit| unit.ranges[0].start)
        .collect();
    (content, sources, partial)
}

#[test]
fn complete_lines_around_a_blank_page_fit_without_truncation() {
    let (text, sources, partial) = excerpt(3, &[3, 2, 1], 5, |number| {
        Ok(match number {
            3 => "甲\r\n乙",
            2 => "\r\n\t",
            _ => "丙",
        }
        .to_owned())
    });
    assert_eq!(text, "甲\n乙\n丙");
    assert_eq!(sources, [3, 3, 1]);
    assert!(!partial);
}

#[test]
fn failed_page_load_cannot_publish_partial_text_or_reads() {
    let mut builder = AuditTextBuilder::new(32, "pdf");
    let result = extract(2, &[1, 2], 32, &mut builder, |number| {
        if number == 1 {
            Ok("first page".into())
        } else {
            Err(PdfError::Pages)
        }
    });
    assert!(matches!(result, Err(PdfError::Pages)));
    let (text, audit, truncated) = builder.finish();
    assert!(text.is_empty() && !truncated);
    assert!(audit.read_ranges.unwrap().is_empty());
    assert!(audit.content_units.unwrap().is_empty());
}

#[test]
fn preview_preserves_the_first_safe_line_source_and_marks_omissions() {
    let (text, sources, partial) = excerpt(3, &[3, 1, 2], 3, |number| {
        Ok(match number {
            3 => "123456.7kg",
            1 => "甲乙。金额123元",
            _ => "丙丁。已验收",
        }
        .to_owned())
    });
    assert_eq!(text, "甲乙。");
    assert_eq!(sources, [1]);
    assert!(partial);
}

#[test]
fn failed_replacement_spends_nothing_and_keeps_lower_priority_lines() {
    let mut overflow = Overflow {
        lines: BTreeMap::new(),
        free: Budget { chars: 6, lines: 2 },
    };
    overflow.retain((0, 0), 0, 4, "abc");
    overflow.retain((1, 0), 1, 2, "d");
    overflow.retain((0, 1), 0, 3, "ef");
    assert_eq!((overflow.free.chars, overflow.free.lines), (0, 0));
    assert_eq!(overflow.lines.len(), 2);
    assert_eq!(overflow.lines[&(0, 0)].text, "abc");
    assert_eq!(overflow.lines[&(1, 0)].text, "d");
}

#[test]
fn minima_favor_cheaper_lines_then_request_order_and_suppress_preview() {
    for (last, expected, source) in [("CC", "AA\nBB", 2), ("丙", "AA\n丙", 4)] {
        let (text, sources, partial) = excerpt(6, &[6, 2, 4], 5, |number| {
            Ok(match number {
                6 => "长标题文字不能全部容纳\nAA",
                2 => "BB",
                _ => last,
            }
            .to_owned())
        });
        assert_eq!(text, expected);
        assert_eq!(sources, [6, source]);
        assert!(partial);
    }
}

#[test]
fn refill_keeps_early_overflow_on_later_pages_and_reclaims_blank_shares() {
    let (text, sources, partial) = excerpt(3, &[3, 1, 2], 17, |number| {
        Ok(match number {
            3 => "a\n1\n2\n3\n4\n5\n6\n7\n8\n9\nx\ny\nz\nw\nu\nv",
            1 => "b\n2222\n3333",
            _ => "",
        }
        .to_owned())
    });
    assert_eq!(text, "a\n1\n2\n3\n4\nb\n2222");
    assert_eq!(sources, [3, 3, 3, 3, 3, 1, 1]);
    assert!(partial);
}

#[test]
fn line_limit_still_applies_when_all_text_fits_the_character_budget() {
    let (text, sources, partial) = excerpt(3, &[3, 2, 1], usize::MAX, |number| {
        Ok(if number == 2 {
            String::new()
        } else {
            "甲\n".repeat(MAX_CONTENT_UNITS)
        })
    });
    assert!(partial);
    assert_eq!(text.lines().count(), MAX_CONTENT_UNITS);
    let (first, last) = sources.split_at(MAX_CONTENT_UNITS.div_ceil(2));
    assert!(first.iter().all(|&page| page == 3));
    assert_eq!(last.len(), MAX_CONTENT_UNITS / 2);
    assert!(last.iter().all(|&page| page == 1));
}

#[test]
fn previews_keep_complete_numeric_sentences_and_words() {
    for value in [
        "应付 12345 元",
        "应付 123.45 万元",
        "应付 １２０ 公斤",
        "Due USD 12,345.67",
        "Due -123.45 kg",
        "Due 8.25 %",
    ] {
        for limit in 1..value.chars().count() {
            let preview = safe_preview(value, limit).unwrap_or("");
            assert!(value.starts_with(preview) && preview.chars().count() <= limit);
            assert!(
                !preview.chars().any(char::is_numeric),
                "{value:?} ({limit}) -> {preview:?}"
            );
        }
        assert_eq!(safe_preview(value, value.chars().count()), Some(value));
    }
    let sentence = "应付 12345 元。";
    assert_eq!(
        safe_preview("应付 12345 元。验收后支付", sentence.chars().count()),
        Some(sentence)
    );
    let sentence = "Paid USD 1,234.50.";
    assert_eq!(
        safe_preview("Paid USD 1,234.50. More details follow.", sentence.len()),
        Some(sentence)
    );
    assert_eq!(safe_preview("Review pending approval", 10), Some("Review"));
    assert_eq!(safe_preview("Quarterly financial review", 5), Some("Quart"));
    assert_eq!(safe_preview("12345 kg", 5), None);
    assert_eq!(safe_preview("Freight\t12345 USD", 13), None);
}

#[test]
fn numeric_periods_preserve_utf8_boundaries_and_sentence_fallback() {
    for (line, expected) in [
        ("甲1 . Next", None),
        ("前文。甲1 . Next", Some("前文。")),
        ("Paid 甲1 . Next", Some("Paid")),
        ("甲 1. Next", Some("甲 1.")),
        ("A1 . Next", Some("A1 .")),
        ("1. Next", None),
    ] {
        let cut = line.strip_suffix(" Next").unwrap().chars().count();
        assert_eq!(safe_preview(line, cut), expected, "{line}");
    }
}

#[test]
fn oversized_numbered_line_never_publishes_a_partial_claim() {
    let (text, sources, partial) = excerpt(1, &[1], 60_000, |_| Ok("1. ".repeat(20_001)));
    assert!(partial);
    assert!(text.is_empty() && sources.is_empty());
}

#[test]
fn dense_pages_are_extracted_once_and_keep_late_fitting_lines() {
    let mut calls = Vec::new();
    let (text, sources, partial) = excerpt(7, &[1, 7, 3], 35, |number| {
        calls.push(number);
        Ok(match number {
            1 => format!(
                "{}cover note",
                "a long line that does not fit the character limit\n".repeat(3000)
            ),
            7 => "Final 4817 USD".to_string(),
            _ => "On review".to_string(),
        })
    });
    assert_eq!(calls, [1, 7, 3]);
    assert!(partial);
    assert_eq!(text, "cover note\nFinal 4817 USD\nOn review");
    assert_eq!(sources, calls);
}
