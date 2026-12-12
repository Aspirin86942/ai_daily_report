use super::*;

#[test]
fn shared_and_inline_extensions_cannot_relabel_cells_or_add_text() {
    let rich = r#"<t>原</t><ext><t>说明</t></ext><p:t>扩展</p:t><p:r><t>外部</t></p:r><r><t>文</t></r><ext><ext><is><t>无关</t></is></ext></ext>"#;
    let table = format!("<sst xmlns:p='urn:extra'><p:si><t>wrong</t></p:si><si>{rich}</si><ext><si/></ext><si><t>next</t></si></sst>");
    let (values, limited) = read_string_table(table.as_bytes(), 10, None, None).unwrap();
    assert!(limited);
    assert_eq!(values, [Some("原文".to_string()), Some("next".to_string())]);
    let sheet = format!("<worksheet xmlns:p='urn:extra'><sheetData><row><c t='inlineStr'><is>{rich}</is><ext><t>extra</t></ext></c></row></sheetData></worksheet>");
    let mut seen = Vec::new();
    visit_sheet_rows(sheet.as_bytes(), 10, 10, None, None, |_, cells| {
        seen.push(cells[0].text.to_string());
        Ok(true)
    })
    .unwrap();
    assert_eq!(seen, ["原文"]);
}

#[test]
fn worksheet_extensions_and_phonetics_do_not_become_cells() {
    let rich = "<r><t>东</t></r><r><t><![CDATA[京]]></t></r><rPh sb='0' eb='2'><t>注<![CDATA[音]]></t></rPh>";
    let xml = format!("<worksheet><sheetData><row><c t='inlineStr'><is>{rich}</is></c></row></sheetData>
        <extLst><ext><x:row xmlns:x='urn:other'><x:c><x:v>wrong</x:v></x:c></x:row></ext></extLst></worksheet>");
    let mut seen = Vec::new();
    let limited = visit_sheet_rows(xml.as_bytes(), 10, 10, None, None, |_, cells| {
        seen.push(cells[0].text.to_string());
        Ok(true)
    })
    .unwrap();
    assert_eq!(seen, ["东京"]);
    assert!(limited);
}

#[test]
fn worksheet_namespaces_preserve_real_addresses_and_reject_foreign_rows() {
    let xml = br#"<x:worksheet xmlns:x="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:z="urn:ext">
        <x:sheetData><z:row r="1"><z:c><z:v>wrong</z:v></z:c></z:row>
        <x:row xmlns:x="urn:other" r="1"/>
        <x:row xmlns:x="urn:other"><x:c><x:v>ignored</x:v></x:c></x:row>
        <x:row r="2"><x:c xmlns:t="urn:test" z:r="D2" r="B2" t="s"><x:v>0</x:v></x:c></x:row>
        </x:sheetData></x:worksheet>"#;
    let mut seen = Vec::new();
    let limited = visit_sheet_rows(xml, 10, 10, None, None, |n, row| {
        seen.push((n, row[0].column, row[0].shared));
        Ok(true)
    })
    .unwrap();
    assert_eq!(seen, [(2, 2, true)]);
    assert!(limited);
}

#[test]
fn worksheet_ambiguous_links_never_reactivate_on_a_later_declaration() {
    let xml = "<Relationships>
        <Relationship Id='a' TargetMode='External' Target='first'/>
        <Relationship Id='a' Target='second'/>
        <Relationship Id='a' Target='third'/>
        <Relationship Id='b' TargetMode='Internal' Target='/xl/worksheets/one.xml'/>
    </Relationships>";
    let links =
        parse_workbook_relationships(xml, Instant::now() + std::time::Duration::from_secs(5))
            .unwrap();
    assert!(links["a"].is_none());
    assert_eq!(links["b"].as_deref(), Some("xl/worksheets/one.xml"));
}

#[test]
fn worksheet_shared_phonetics_preserve_the_visible_text_and_positions() {
    let xml = "<sst><si><t>東京</t><rPh sb='0' eb='2'><t><![CDATA[トウキョウ]]></t></rPh></si><si><t>next</t></si></sst>";
    let (items, limited) = read_string_table(xml.as_bytes(), 10, None, None).unwrap();
    assert_eq!(items, [Some("東京".into()), Some("next".into())]);
    assert!(!limited);
}

#[test]
fn byte_windows_keep_only_closed_rows_and_shared_strings() {
    let first = "<worksheet><sheetData><row r=\"1\"><c t=\"str\"><v>完整</v></c></row>";
    let second = "<row r=\"2\"><c t=\"str\"><v>采购&amp;<![CDATA[交付]]></v></c></row>";
    let xml = format!("{first}{second}</sheetData></worksheet>");
    for n in first.len()..xml.len() {
        let mut numbers = Vec::new();
        assert!(visit_sheet_rows(
            &xml.as_bytes()[..n],
            10,
            10,
            None,
            Some(n as u64),
            |number, _| {
                numbers.push(number);
                Ok(true)
            }
        )
        .unwrap_or_else(|e| panic!("row cut {n}: {e}")));
        assert_eq!(
            numbers,
            if n >= first.len() + second.len() {
                vec![1, 2]
            } else {
                vec![1]
            }
        );
    }
    let first = "<sst><si><t>完整</t></si>";
    let second = "<si><r><t>采购&amp;<![CDATA[交付]]></t></r></si>";
    let xml = format!("{first}{second}</sst>");
    for n in first.len()..xml.len() {
        let (strings, limited) = read_string_table(&xml.as_bytes()[..n], 10, None, Some(n as u64))
            .unwrap_or_else(|e| panic!("string cut {n}: {e}"));
        assert!(limited);
        assert_eq!(strings[0].as_deref(), Some("完整"));
        assert_eq!(
            strings.get(1).and_then(Option::as_deref),
            (n >= first.len() + second.len()).then_some("采购&交付")
        );
    }
    assert!(read_string_table(b"<sst><si><t>x".as_slice(), 10, None, None).is_err());
    let invalid = b"<sst><si><t>\xff</t></si></sst>";
    assert!(read_string_table(invalid.as_slice(), 10, None, None).is_err());
    let bad_end = b"<sst><si></bad>";
    assert!(read_string_table(bad_end.as_slice(), 10, None, Some(bad_end.len() as u64)).is_err());
    let invalid = b"<sst><si><t><![CDATA[\xff]]></t></si></sst>";
    assert!(read_string_table(invalid, 10, None, None).is_err());
    let invalid = b"<sst><!bad><si/>";
    assert!(read_string_table(invalid, 10, None, Some(invalid.len() as u64)).is_err());
    assert!(read_string_table(b"<sst><!", 10, None, None).is_err());
    assert!(visit_sheet_rows(
        b"<worksheet><row><c>".as_slice(),
        10,
        10,
        None,
        None,
        |_, _| Ok(true)
    )
    .is_err());
}

#[test]
fn empty_shared_items_keep_their_index_and_cannot_be_nested() {
    let xml = b"<sst><si/><si><t>alpha</t><r><t>&amp;beta</t></r></si></sst>";
    let (items, limited) = read_string_table(xml, 10, None, None).unwrap();
    assert!(!limited);
    assert_eq!(items[0].as_deref(), Some(""));
    assert_eq!(items[1].as_deref(), Some("alpha&beta"));
    assert!(read_string_table(b"<sst><si><si/></si></sst>", 10, None, None).is_err());
}

#[test]
fn oversized_shared_items_leave_a_hole_without_renumbering_later_values() {
    let xml = format!(
        "<sst><si><t>{}</t></si><si/><si><t>last</t></si></sst>",
        "x".repeat(MAX_TEXT_BYTES + 1)
    );
    let (items, limited) = read_string_table(xml.as_bytes(), 10, None, None).unwrap();
    assert!(limited);
    assert_eq!(items, [None, Some(String::new()), Some("last".into())]);
}

#[test]
fn simple_values_borrow_xml_and_split_text_preserves_the_decoded_cell() {
    let xml = br#"<worksheet><sheetData><row r="2">
        <c t="str" r="C&#50;"><v>123</v></c>
        <c r="D2" t="inlineStr"><is><r><t>a</t></r><r><t>&amp;b</t></r></is></c>
        <c><f>SUM(A1:B1)</f><v>9</v></c>
    </row></sheetData></worksheet>"#;
    let mut seen = false;
    assert!(!visit_sheet_rows(xml, 2, 5, None, None, |number, cells| {
        seen = true;
        assert_eq!((number, cells.len()), (2, 3));
        assert_eq!(cells[0].column, 3);
        assert!(matches!(cells[0].text, Cow::Borrowed("123")));
        assert_eq!(cells[1].text, "a&b");
        assert_eq!(cells[2].column, 5);
        assert_eq!(cells[2].formula, "SUM(A1:B1)");
        assert_eq!(cells[2].text, "9");
        Ok(true)
    })
    .unwrap());
    assert!(seen);
}

#[test]
fn cdata_preserves_numbers_formulas_and_literal_entities() {
    let xml = br#"<worksheet><sheetData><row r="3">
        <c><f>S<![CDATA[UM(A1:A2)]]></f><v>12<![CDATA[34]]>56</v></c>
        <c t="inlineStr"><is><t>&amp;<![CDATA[&amp;<]]>&lt;</t></is></c>
    </row></sheetData></worksheet>"#;
    let mut seen = false;
    assert!(!visit_sheet_rows(xml, 3, 2, None, None, |n, cells| {
        seen = true;
        assert_eq!(cells[0].text, "123456");
        assert!(vertical_sum_formula(&cells[0].formula, n));
        assert_eq!(cells[1].text, "&&amp;<<");
        Ok(true)
    })
    .unwrap());
    assert!(seen);
}

#[test]
fn cdata_shared_strings_obey_size_limits_and_preserve_indexes() {
    let xml = format!(
        "<sst><si><t>x<![CDATA[{}]]></t></si><si><t>甲&amp;<![CDATA[&lt;乙]]></t></si></sst>",
        "x".repeat(MAX_TEXT_BYTES)
    );
    let (items, limited) = read_string_table(xml.as_bytes(), 10, None, None).unwrap();
    assert!(limited);
    assert_eq!(items, [None, Some("甲&&lt;乙".into())]);
}

#[test]
fn expired_worksheet_deadline_emits_no_unread_rows() {
    let xml = b"<worksheet><sheetData><row><c><v>7</v></c></row></sheetData></worksheet>";
    let limited = visit_sheet_rows(
        xml.as_slice(),
        10,
        10,
        Some(Instant::now()),
        None,
        |_, _| panic!("expired worksheet scan emitted a row"),
    )
    .unwrap();
    assert!(limited);
}

#[test]
fn xml_deadline_checks_long_tokens_rows_and_even_tiny_events() {
    use std::time::Duration;

    let mut clock = XmlDeadline::new(Some(Instant::now() + Duration::from_secs(60)));
    assert!(!clock.expired(0, true));
    clock.end = Some(Instant::now());
    for pos in 1..=255 {
        assert!(!clock.expired(pos, false));
    }
    assert!(clock.expired(256, false));
    assert!(clock.expired(256 + 16 * 1024, false));
    assert!(clock.expired(257 + 16 * 1024, true));
}

#[test]
fn timeout_before_a_long_cell_keeps_only_the_previous_complete_row() {
    let xml = format!(
        "<worksheet><sheetData><row r='1'><c><v>7</v></c></row>\
        <row r='2'><c><v>{}</v></c></row></sheetData></worksheet>",
        "x".repeat(80 * 1024)
    );
    let deadline = Instant::now() + std::time::Duration::from_secs(1);
    let mut emitted = Vec::new();
    let limited = visit_sheet_rows(xml.as_bytes(), 10, 10, Some(deadline), None, |n, _| {
        emitted.push(n);
        // Simulate time consumed handling an already completed row.
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        Ok(true)
    })
    .unwrap();
    assert!(limited);
    assert_eq!(emitted, [1]);
}

#[test]
fn wrapped_vertical_sum_is_a_total_but_horizontal_sum_is_not() {
    assert!(vertical_sum_formula("ROUND(SUM($B$2:$B$8),2)", 9));
    assert!(vertical_sum_formula("SUBTOTAL(109,B2:B8)", 9));
    assert!(!vertical_sum_formula("ROUND(SUM(B9:H9),2)", 9));
    assert!(!vertical_sum_formula("SUM(B2:B9)", 9));
}
