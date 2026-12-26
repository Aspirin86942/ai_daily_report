use super::*;

#[test]
fn final_truncation_keeps_independent_input_and_output_limits() {
    for omitted in [false, true] {
        for overflow in [false, true] {
            let mut builder = AuditTextBuilder::new(1, "text");
            assert!(builder.push("甲", ContentUnitKind::Text, vec![]));
            if overflow {
                assert!(!builder.push("乙", ContentUnitKind::Text, vec![]));
            }
            let (text, audit, truncated) = builder.finish_with_omissions(omitted);
            assert_eq!(truncated, omitted || overflow);
            assert_eq!(text, "甲");
            assert_eq!(audit.usable_chars, Some(1));
            audit.validate(&text).unwrap();
        }
    }
}

#[test]
fn a_group_at_the_byte_limit_commits_all_units_or_none() {
    let mut builder = AuditTextBuilder::new(100, "xlsx");
    assert!(builder.push("123456789", ContentUnitKind::Text, vec![]));
    // 使用有效的读取位置填充大部分元数据，只留最后一组的边界。
    for row in 1..=10_000 {
        if MAX_AUDIT_BYTES - builder.audit_bytes < 300_000 {
            break;
        }
        builder.read(SourceRange::new(
            SourceRangeUnit::SheetRow,
            row,
            row + 1,
            Some("表".repeat(128)),
        ));
    }
    let original = &builder.audit;
    let mut ranges = vec![
        SourceRange::new(SourceRangeUnit::SheetRow, 1, 2, Some(String::new()));
        MAX_RANGES_PER_UNIT
    ];
    let group = |ranges| {
        [
            (ContentUnitKind::TableHeader, 2, vec![]),
            (ContentUnitKind::Total, 1, ranges),
        ]
    };
    let mut trial = original.clone();
    let mut trial_bytes = builder.audit_bytes;
    assert!(trial.try_append_units(&mut trial_bytes, 'e', group(ranges.clone())));
    let mut spare = MAX_AUDIT_BYTES - trial_bytes;
    for range in &mut ranges {
        let escaped = (spare / 6).min(MAX_RANGE_LABEL_CHARS - 6);
        spare -= 6 * escaped;
        let plain = spare.min(5);
        spare -= plain;
        range.label = Some("\u{1}".repeat(escaped) + &"x".repeat(plain));
    }
    assert_eq!(spare, 0);
    let mut over = ranges.clone();
    over[0].label.as_mut().unwrap().push('x');
    let mut audit = original.clone();
    let mut bytes = builder.audit_bytes;
    assert!(!audit.try_append_units(&mut bytes, 'e', group(over)));
    assert_eq!((&audit, bytes), (original, builder.audit_bytes));
    assert!(audit.try_append_units(&mut bytes, 'e', group(ranges)));
    assert_eq!(bytes, MAX_AUDIT_BYTES);
    assert_eq!(serde_json::to_vec(&audit).unwrap().len(), bytes);
    assert_eq!(audit.usable_chars, Some(10));
    audit.validate("123456789\n表头\n𠮷").unwrap();
    let last = &audit.content_units.unwrap()[2];
    assert_eq!(
        (last.unit_id.as_str(), last.text_start, last.text_end),
        ("e3", 13, 14)
    );
}

#[test]
fn invalid_group_lengths_cannot_overflow_or_leave_partial_units() {
    let mut builder = AuditTextBuilder::new(100, "text");
    assert!(builder.push("原始", ContentUnitKind::Text, vec![]));
    let before = builder.audit.clone();
    for (chars, initial) in [
        (0, builder.audit_bytes),
        (u64::MAX, builder.audit_bytes),
        (1, usize::MAX),
    ] {
        let mut bytes = initial;
        let parts = [
            (ContentUnitKind::Heading, 1, vec![]),
            (ContentUnitKind::Text, chars, vec![]),
        ];
        assert!(!builder.audit.try_append_units(&mut bytes, 'e', parts));
        assert_eq!(before, builder.audit);
        assert_eq!(initial, bytes);
    }
}

#[test]
fn a_rejected_group_leaves_the_final_unit_slot_free() {
    let mut builder = AuditTextBuilder::new(30_000, "text");
    for _ in 1..MAX_CONTENT_UNITS {
        assert!(builder.push("甲", ContentUnitKind::Text, vec![]));
    }
    let prior = builder.audit.clone();
    let parts = [
        (ContentUnitKind::Heading, 1, vec![]),
        (ContentUnitKind::Text, 1, vec![]),
    ];
    assert!(!builder
        .audit
        .try_append_units(&mut builder.audit_bytes, 'e', parts));
    assert_eq!(builder.audit, prior);
    assert!(builder.push("乙", ContentUnitKind::Text, vec![]));
    assert!(!builder.push("丙", ContentUnitKind::Text, vec![]));
    assert_eq!(
        builder.audit_bytes,
        serde_json::to_vec(&builder.audit).unwrap().len()
    );
    let (text, audit, truncated) = builder.finish();
    audit.validate(&text).unwrap();
    assert!(truncated && text.ends_with("甲\n乙"));
    assert_eq!(
        audit.content_units.unwrap().last().unwrap().unit_id,
        "u10000"
    );
}

#[test]
fn incremental_audit_size_matches_serialized_ranges_and_units() {
    let mut builder = AuditTextBuilder::new(30_000, "xlsx");
    for page in 1..=10_001 {
        let range = SourceRange::new(
            SourceRangeUnit::SheetRow,
            page,
            page,
            Some("采购\"表".into()),
        );
        builder.read(range.clone());
        builder.read(range.clone());
        if page <= 100 {
            assert!(builder.push("金额为十元", ContentUnitKind::TableRow, vec![range]));
        }
        if page == 10_000 {
            assert_eq!(builder.audit.read_ranges.as_ref().unwrap().len(), 10_000);
        }
        if matches!(page, 1 | 2 | 20 | 100 | 512 | 513 | 10_000 | 10_001) {
            assert_eq!(
                builder.audit_bytes,
                serde_json::to_vec(&builder.audit).unwrap().len()
            );
        }
    }
    assert!(builder.audit.read_ranges.is_none());
    let too_large = SourceRange::new(
        SourceRangeUnit::SheetRow,
        1,
        1,
        Some("z".repeat(MAX_AUDIT_BYTES)),
    );
    assert!(!builder.push("x", ContentUnitKind::Text, vec![too_large]));
    assert_eq!(
        builder.audit_bytes,
        serde_json::to_vec(&builder.audit).unwrap().len()
    );
}

#[test]
fn exact_units_preserve_tabs_and_reject_oversized_range_lists_atomically() {
    let mut builder = AuditTextBuilder::new(10, "text");
    let range = SourceRange::new(SourceRangeUnit::TextChar, 0, 3, None);
    builder.read(range.clone());
    for encoding in ["utf-8-sig", "utf-8"] {
        builder.set_encoding(encoding);
        assert_eq!(
            builder.audit_bytes,
            serde_json::to_vec(&builder.audit).unwrap().len()
        );
    }
    assert!(builder.push_exact(
        "\t列\t",
        ContentUnitKind::TableRow,
        vec![range.clone(); MAX_RANGES_PER_UNIT]
    ));
    assert!(!builder.push_exact(
        "X",
        ContentUnitKind::Text,
        vec![range.clone(); MAX_RANGES_PER_UNIT + 1]
    ));
    assert!(builder.push(" Y ", ContentUnitKind::Text, vec![range.clone()]));
    let (content, audit, truncated) = builder.finish();
    assert_eq!(content, "\t列\t\nY");
    assert!(truncated);
    assert_eq!(audit.read_ranges, Some(vec![range]));
    assert_eq!(audit.encoding.as_deref(), Some("utf-8"));
    assert_eq!(audit.usable_chars, Some(4));
    let units = audit.content_units.as_ref().unwrap();
    assert_eq!((units[0].text_start, units[0].text_end), (0, 3));
    assert_eq!((units[1].text_start, units[1].text_end), (4, 5));
    audit.validate(&content).unwrap();
}

#[test]
fn original_rows_and_unicode_units_are_bounded() {
    let text = "金额1234.56元𠀀。";
    let range = SourceRange::new(SourceRangeUnit::SheetRow, 2, 3, Some("采购".into()));
    let audit = ParsedContentAudit {
        read_ranges: Some(vec![range.clone()]),
        content_units: Some(vec![ContentUnit {
            unit_id: "row-2".into(),
            kind: ContentUnitKind::TableRow,
            text_start: 0,
            text_end: text.chars().count() as u64,
            ranges: vec![range],
        }]),
        usable_chars: Some(text.chars().count() as u64),
        ..Default::default()
    };
    assert!(audit.validate(text).is_ok());
    assert!(audit.validate("金额1234.56元𠀀").is_err());
    assert!(SourceRange::new(SourceRangeUnit::PdfPage, 0, 1, None)
        .validate()
        .is_err());
}

#[test]
fn unknown_and_verified_empty_ranges_have_different_wire_values() {
    let unknown = ParsedContentAudit::default();
    let empty = ParsedContentAudit {
        read_ranges: Some(vec![]),
        content_units: Some(vec![]),
        usable_chars: Some(0),
        ..Default::default()
    };
    assert!(empty.validate("").is_ok());
    assert_ne!(
        serde_json::to_value(unknown).unwrap(),
        serde_json::to_value(empty).unwrap()
    );
}
