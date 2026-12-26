use super::*;

fn deadline() -> Instant {
    Instant::now() + std::time::Duration::from_secs(5)
}

#[test]
fn last_worksheet_address_survives_but_out_of_grid_addresses_are_rejected() {
    for address in ["XFD1048576", "XFE1048576", "XFD1048577"] {
        let sheet = format!("<worksheet><sheetData><row><c r='{address}'><v>5</v></c></row></sheetData></worksheet>");
        let mut seen = Vec::new();
        let result = visit_sheet_rows(sheet.as_bytes(), 1, 16_384, None, None, |n, cells| {
            seen.push((n, cells[0].column));
            Ok(true)
        });
        if address == "XFD1048576" {
            result.unwrap();
            assert_eq!(seen, [(1_048_576, 16_384)]);
        } else {
            assert_eq!(result.unwrap_err(), "invalid worksheet cell reference");
            assert!(seen.is_empty());
        }
    }
}

#[test]
fn sheet_positions_follow_physical_order_and_keep_ambiguous_rows_empty() {
    let xml = br#"<worksheet><sheetData>
      <row r="2"><c r="A2"><v>1</v></c><c r="A2"/></row>
      <row><c><v>2</v></c><c/><c r="C7"><v>3</v></c></row>
      <row><c r="XFD8"/><c r="XFD8"/><c><v>9</v></c><c r="B8"><v>4</v></c></row>
      <row r="7"><c><v>5</v></c></row>
      <row r="64"/><row><c><v>6</v></c></row><row r="64"/>
    </sheetData></worksheet>"#;
    let mut rows = Vec::new();
    let truncated = visit_sheet_rows(xml, 7, 3, None, None, |number, cells| {
        rows.push((
            number,
            cells.iter().map(|cell| cell.column).collect::<Vec<_>>(),
        ));
        Ok(true)
    })
    .unwrap();
    assert!(truncated);
    assert_eq!(
        rows,
        [
            (2, vec![]),
            (7, vec![1, 3]),
            (8, vec![2]),
            (7, vec![]),
            (65, vec![1]),
            (64, vec![]),
        ]
    );
}

#[test]
fn sheet_positions_preserve_limit_and_address_error_order() {
    let scan = |rows: &str, limit| {
        let xml = format!("<worksheet><sheetData>{rows}</sheetData></worksheet>");
        visit_sheet_rows(xml.as_bytes(), limit, 2, None, None, |_, _| Ok(true))
    };
    let tail = "<row r='1048576'/><row r='0'/>";
    assert_eq!(scan(tail, 1), Ok(true));
    assert_eq!(scan(tail, 2).unwrap_err(), "invalid worksheet row number");
    assert_eq!(scan("<row r='1048576'/><row/>", 2), Ok(true));
    assert_eq!(
        scan("<row r='1048576'/><row></row>", 2).unwrap_err(),
        "invalid worksheet row number"
    );
    for conflict in [
        "<row r='4'><c r='C3'/></row>",
        "<row><c r='A2'/><c r='B3'/></row>",
    ] {
        assert_eq!(
            scan(conflict, 1).unwrap_err(),
            "worksheet row disagrees with cell reference"
        );
    }
}

#[test]
fn extension_cells_neither_erase_a_real_row_nor_advance_implicit_addresses() {
    for extra in [
        "<m:c/>",
        "<m:c r='A2'><v>999</v></m:c>",
        "<extLst><ext><m:c/><c r='A2'><v>999</v></c></ext></extLst>",
        "<m:row><c r='B2'><v>999</v></c></m:row>",
    ] {
        let sheet = format!(
            "<worksheet xmlns:m='urn:meta'><sheetData><row r='2'>
            <c r='A2' t='inlineStr'><is><t>客户甲</t></is></c>{extra}
            <c><v>101.25</v></c>{extra}</row></sheetData></worksheet>"
        );
        let mut seen = Vec::new();
        let limited = visit_sheet_rows(sheet.as_bytes(), 1, 2, None, None, |n, cells| {
            seen.extend(cells.iter().map(|c| (n, c.column, c.text.to_string())));
            Ok(true)
        })
        .unwrap();
        assert_eq!(
            seen,
            [(2, 1, "客户甲".into()), (2, 2, "101.25".into())],
            "{extra}"
        );
        assert!(!limited, "{extra}");
    }
}

#[test]
fn nested_extension_text_cannot_enter_a_value_or_close_the_real_field() {
    let rich = "<r><t>前<m:t>假的</m:t>后</t></r><t>甲<m:x><t>假</t></m:x>乙</t>";
    let table = format!("<sst xmlns:m='urn:meta'><si>{rich}</si><si><t>后项</t></si></sst>");
    let (strings, limited) = read_string_table(table.as_bytes(), 10, None, None).unwrap();
    assert_eq!(strings, [Some("前后甲乙".into()), Some("后项".into())]);
    assert!(!limited);
    let sheet = format!(
        "<worksheet xmlns:m='urn:meta'><sheetData><row>
        <c t='inlineStr'><is>{rich}</is></c>
        <c><f>SUM(<m:f>0</m:f>A1:A2)</f><v>10<m:v>999</m:v>1</v></c>
        <c t='s'><v><m:x>9</m:x>1</v></c></row></sheetData></worksheet>"
    );
    let mut seen = false;
    visit_sheet_rows(sheet.as_bytes(), 1, 3, None, None, |_, row| {
        seen = true;
        assert_eq!(row.len(), 3);
        assert_eq!(row[0].text, "前后甲乙");
        assert_eq!(row[1].text, "101");
        assert_eq!(row[1].formula, "SUM(A1:A2)");
        assert!(row[2].shared && row[2].text == "1");
        Ok(true)
    })
    .unwrap();
    assert!(seen);
}

#[test]
fn workbook_sheet_ids_follow_the_relationship_namespace_and_direct_parent() {
    for (sheet_ns, rel_ns) in [
        (
            "http://schemas.openxmlformats.org/spreadsheetml/2006/main",
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
        ),
        (
            "http://purl.oclc.org/ooxml/spreadsheetml/main",
            "http://purl.oclc.org/ooxml/officeDocument/relationships",
        ),
    ] {
        let book = format!(
            "<s:workbook xmlns:s='{sheet_ns}' xmlns:m='urn:meta' xmlns:r='{rel_ns}'>
            <m:sheets><s:sheet name='wrong' r:id='bad'/></m:sheets>
            <s:sheets>
              <m:sheet name='wrong' r:id='a'/>
              <s:sheet m:name='wrong' name='收款&amp;费用' m:id='b' r:id='a'/>
              <s:sheet name='交付' xmlns:id='{rel_ns}' id:id='b' m:id='a'/>
              <m:ext><s:sheet name='wrong' r:id='a'/></m:ext>
            </s:sheets>
            <s:extLst><s:ext><s:sheet name='wrong' r:id='b'/></s:ext></s:extLst>
            </s:workbook>"
        );
        let (sheets, limited) = parse_workbook_sheets(&book, 2, deadline()).unwrap();
        assert_eq!(
            sheets
                .iter()
                .map(|s| (s.name.as_str(), s.rel_id.as_str()))
                .collect::<Vec<_>>(),
            [("收款&费用", "a"), ("交付", "b")]
        );
        assert!(!limited);
    }
    let plain = "<workbook><sheets><sheet name='simple' id='a'/></sheets></workbook>";
    assert_eq!(
        parse_workbook_sheets(plain, 1, deadline()).unwrap().0[0].rel_id,
        "a"
    );
}

#[test]
fn relationship_directory_ignores_extensions_and_rejects_fake_protocols() {
    let xml = "<p:Relationships xmlns:p='http://schemas.openxmlformats.org/package/2006/relationships' xmlns:m='urn:meta'>
        <m:Relationship Id='a' Target='fake.xml'/>
        <p:ext><p:Relationship Id='a' Target='fake.xml'/></p:ext>
        <p:Relationship m:Id='wrong' Id='a' m:Target='wrong' Target='worksheets/a.xml' Type='http://purl.oclc.org/ooxml/officeDocument/relationships/worksheet'/>
        <p:Relationship Id='bad' Target='fake.xml' Type='urn:fake/worksheet'/>
        <p:Relationship Id='ext' TargetMode='External' Target='worksheets/a.xml'/>
        </p:Relationships>";
    let links = parse_workbook_relationships(xml, deadline()).unwrap();
    assert_eq!(links["a"].as_deref(), Some("xl/worksheets/a.xml"));
    assert!(!links.contains_key("wrong"));
    assert!(links["bad"].is_none() && links["ext"].is_none());
}

#[test]
fn foreign_defaults_and_rebound_prefixes_cannot_supply_values_or_relationships() {
    let ns = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    let sheet = format!(
        "<worksheet xmlns='{ns}'><sheetData><row>
        <c xmlns=''><v>999</v></c><c><v xmlns=''>888</v><v>123</v></c>
        <c t='inlineStr'><is><t xmlns=''>假</t><r><t>真</t></r></is></c>
        </row></sheetData></worksheet>"
    );
    let mut cells = Vec::new();
    visit_sheet_rows(sheet.as_bytes(), 1, 2, None, None, |_, row| {
        cells.extend(row.iter().map(|cell| (cell.column, cell.text.to_string())));
        Ok(true)
    })
    .unwrap();
    assert_eq!(cells, [(1, "123".into()), (2, "真".into())]);
    let table = format!("<sst xmlns='{ns}'><si><t xmlns=''>假</t><t>真</t></si></sst>");
    assert_eq!(
        read_string_table(table.as_bytes(), 5, None, None)
            .unwrap()
            .0,
        [Some("真".into())]
    );
    let book = format!("<workbook xmlns='{ns}' xmlns:r='http://schemas.openxmlformats.org/officeDocument/2006/relationships'>
        <sheets>
          <sheet name='revoked' xmlns:r='urn:ext' r:id='wrong'/>
          <sheet name='plain' id='wrong'/>
          <sheet name='ok' r:id='right'/>
        </sheets></workbook>");
    let (sheets, limited) = parse_workbook_sheets(&book, 8, deadline()).unwrap();
    assert!(limited);
    assert_eq!(sheets.len(), 1);
    assert_eq!(sheets[0].rel_id, "right");
}

#[test]
fn workbook_conflicts_never_attach_one_payload_to_multiple_labels() {
    let links = parse_workbook_relationships(
        "<Relationships><Relationship Id='a' Target='worksheets/a.xml'/>
         <Relationship Id='b' Target='worksheets/b.xml'/>
         <Relationship Id='alias' Target='/xl/worksheets/A.xml'/>
         <Relationship Id='ok' Target='worksheets/ok.xml'/></Relationships>",
        deadline(),
    )
    .unwrap();
    for conflict in [
        "<sheet name='B' id='a'/>",
        "<sheet name='B' id='alias'/>",
        "<sheet name='a' id='b'/>",
        "<sheet name='B' id='b' sheetId='01'/>",
    ] {
        let book = format!(
            "<workbook><sheets><sheet name='A' id='a' sheetId='1'/>{conflict}
            <sheet name='other' id='ok'/></sheets></workbook>"
        );
        let (refs, _) = parse_workbook_sheets(&book, 10, deadline()).unwrap();
        assert_eq!(
            sheet_paths(&refs, &links),
            [None, None, Some("xl/worksheets/ok.xml")]
        );
    }
    let rel = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    let conflict = format!(
        "<workbook xmlns:a='{rel}' xmlns:b='{rel}'><sheets>
        <sheet name='A' a:id='a' b:id='b'/></sheets></workbook>"
    );
    assert!(parse_workbook_sheets(&conflict, 10, deadline()).is_err());
    assert!(parse_workbook_relationships(
        "<Relationships><Relationship Id='a' Target='a' Target='b'/></Relationships>",
        deadline()
    )
    .is_err());
}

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
fn element_bytes_and_doctype_are_checked_before_the_deadline() {
    let tag = |length| format!("<s a='{}'/>", "x".repeat(length - "s a=''".len()));
    let exact = tag(512 * 1024);
    let mut xml = WorksheetXml::new(exact.as_bytes(), None, None);
    assert!(matches!(
        xml.next(|_| false).unwrap(),
        Some(Event::Empty(_))
    ));
    assert_eq!(xml.depth, 0);

    for (input, reason) in [
        (tag(512 * 1024 + 1), "spreadsheet XML element limit"),
        (
            "<!DOCTYPE s><s/>".into(),
            "spreadsheet XML document type is unsupported",
        ),
    ] {
        let mut xml = WorksheetXml::new(input.as_bytes(), Some(Instant::now()), None);
        assert_eq!(
            xml.next(|_| panic!("invalid token reached the clock"))
                .unwrap_err(),
            reason
        );
    }
}

#[test]
fn only_open_elements_consume_the_inclusive_depth_limit() {
    let input = format!("{}<a/><b>", "<a>".repeat(MAX_XML_DEPTH));
    let mut xml = WorksheetXml::new(input.as_bytes(), None, None);
    for depth in 1..=MAX_XML_DEPTH {
        assert!(matches!(
            xml.next(|_| false).unwrap(),
            Some(Event::Start(_))
        ));
        assert_eq!(xml.depth, depth);
    }
    assert!(matches!(
        xml.next(|_| false).unwrap(),
        Some(Event::Empty(_))
    ));
    assert_eq!(
        xml.next(|_| false).unwrap_err(),
        "spreadsheet XML nesting limit"
    );
}

#[test]
fn namespace_on_an_empty_element_applies_to_exactly_one_event() {
    let xml = b"<sst><si xmlns='foreign'/><si><t>kept</t></si></sst>";
    let (strings, limited) = read_string_table(xml, 2, None, None).unwrap();
    assert!(limited);
    assert_eq!(strings, [Some("kept".into())]);

    let xml = b"<sst><si><t xmlns='foreign'/><t>kept</t></si></sst>";
    let (strings, limited) = read_string_table(xml, 2, None, None).unwrap();
    assert!(!limited);
    assert_eq!(strings, [Some("kept".into())]);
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
