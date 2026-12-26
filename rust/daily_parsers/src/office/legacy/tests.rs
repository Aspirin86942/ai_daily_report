use super::*;
use std::time::Duration;

fn record(output: &mut Vec<u8>, kind: u16, body: &[u8]) {
    output.extend_from_slice(&kind.to_le_bytes());
    output.extend_from_slice(&(body.len() as u16).to_le_bytes());
    output.extend_from_slice(body);
}

fn workbook(globals: &[u8], sheets: &[&[u8]]) -> Vec<u8> {
    // 每条 BOUNDSHEET 记录占 10 字节，工作簿及每张表各有一条 4 字节 EOF。
    let mut output = globals.to_vec();
    let mut offset = (globals.len() + sheets.len() * 10 + 4) as u32;
    for sheet in sheets {
        let mut body = [0; 6];
        body[..4].copy_from_slice(&offset.to_le_bytes());
        record(&mut output, 0x0085, &body);
        offset += sheet.len() as u32 + 4;
    }
    record(&mut output, 0x000a, &[]);
    for sheet in sheets {
        output.extend_from_slice(sheet);
        record(&mut output, 0x000a, &[]);
    }
    output
}

#[test]
fn xls_dense_and_formula_budgets_accumulate_across_sheets() {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut sheet = Vec::new();
    record(&mut sheet, 0x0203, &[0; 4]);
    record(&mut sheet, 0x0203, &[0x5f, 0xea, 1, 0]); // 60,000 rows by two columns
    validate_workbook(&workbook(&[], &[&sheet, &sheet]), deadline).unwrap();
    let mut extra = Vec::new();
    record(&mut extra, 0x0203, &[0; 4]);
    assert_eq!(
        validate_workbook(&workbook(&[], &[&sheet, &sheet, &extra]), deadline).unwrap_err(),
        "XLS dense range limit"
    );

    let mut formulas = Vec::new();
    for _ in 0..96 {
        record(&mut formulas, 0x0006, &[0; 1024]);
    }
    validate_workbook(&workbook(&[], &[&formulas, &formulas]), deadline).unwrap();
    let mut extra = Vec::new();
    record(&mut extra, 0x0006, &[0; 4]);
    assert_eq!(
        validate_workbook(&workbook(&[], &[&formulas, &formulas, &extra]), deadline).unwrap_err(),
        "XLS formula work limit"
    );
}

#[test]
fn xls_shared_string_copies_include_continuations_and_ignore_missing_entries() {
    let deadline = Instant::now() + Duration::from_secs(5);
    // One 16,384-character entry, split across two records. Each reference costs 48 KiB.
    let mut first = vec![0; 8];
    first.extend_from_slice(&[0, 0x40, 1]);
    first.resize(first.len() + 16_384, 0);
    let mut continuation = vec![0; 16_385];
    continuation[0] = 1;
    let mut globals = Vec::new();
    record(&mut globals, 0x00fc, &first);
    record(&mut globals, 0x003c, &continuation);
    let mut sheet = Vec::new();
    for _ in 0..128 {
        record(&mut sheet, 0x00fd, &[0; 10]);
    }
    let mut extra = Vec::new();
    record(&mut extra, 0x00fd, &[0, 0, 0, 0, 0, 0, 1, 0, 0, 0]);
    validate_workbook(&workbook(&globals, &[&sheet, &sheet, &extra]), deadline).unwrap();
    record(&mut extra, 0x00fd, &[0; 10]);
    assert_eq!(
        validate_workbook(&workbook(&globals, &[&sheet, &sheet, &extra]), deadline).unwrap_err(),
        "XLS shared string memory limit"
    );
}

#[test]
fn xls_nested_records_and_formula_strings_keep_sheet_local_coordinates() {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut sheet = Vec::new();
    record(&mut sheet, 0x0809, &[]);
    record(&mut sheet, 0x0006, &[0xff, 0xff, 0xff, 0]);
    record(&mut sheet, 0x0809, &[]);
    record(&mut sheet, 0x0203, &[]);
    record(&mut sheet, 0x000a, &[]);
    record(&mut sheet, 0x0207, &[]);
    let mut next = Vec::new();
    record(&mut next, 0x0207, &[]);
    record(&mut next, 0x0203, &[0; 4]);
    validate_workbook(&workbook(&[], &[&sheet, &next]), deadline).unwrap();

    let mut multi = vec![0; 18];
    multi[2] = 254;
    let mut cells = Vec::new();
    record(&mut cells, 0x00bd, &multi);
    validate_workbook(&workbook(&[], &[&cells]), deadline).unwrap();
    multi[2] = 255;
    record(&mut cells, 0x00bd, &multi);
    assert_eq!(
        validate_workbook(&workbook(&[], &[&cells]), deadline).unwrap_err(),
        "invalid XLS column"
    );
}

#[test]
fn xls_record_count_includes_the_directory_and_all_sheet_terminators() {
    let deadline = Instant::now() + Duration::from_secs(5);
    let first = [0x34, 0x12, 0, 0].repeat(60_000);
    let mut next = [0x34, 0x12, 0, 0].repeat(59_995);
    validate_workbook(&workbook(&[], &[&first, &next]), deadline).unwrap();
    record(&mut next, 0x1234, &[]);
    assert_eq!(
        validate_workbook(&workbook(&[], &[&first, &next]), deadline).unwrap_err(),
        "XLS record limit"
    );
}

#[test]
fn xls_rejects_extreme_dimensions_and_sparse_dense_expansion() {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut declared = Vec::new();
    let mut dimensions = [0; 14];
    dimensions[4..8].copy_from_slice(&65_536u32.to_le_bytes());
    dimensions[10..12].copy_from_slice(&256u16.to_le_bytes());
    record(&mut declared, 0x0200, &dimensions);
    assert!(validate_workbook(&workbook(&[], &[&declared]), deadline)
        .unwrap_err()
        .contains("dimension"));

    let mut sparse = Vec::new();
    record(&mut sparse, 0x0203, &[0; 14]);
    let mut far_cell = [0; 14];
    far_cell[..4].copy_from_slice(&[0xff, 0xff, 0xff, 0x00]);
    record(&mut sparse, 0x0203, &far_cell);
    assert!(validate_workbook(&workbook(&[], &[&sparse]), deadline)
        .unwrap_err()
        .contains("dense range"));
}
