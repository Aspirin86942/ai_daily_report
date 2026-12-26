use super::*;
use daily_parsers::contract::{ParsedContentAudit, SourceRange};

#[test]
fn frozen_reply_produces_identical_publication_bytes_at_each_worker_count() {
    use crate::{
        config::AppConfig,
        model::personal::PersonalOutput,
        run::personal::new_input,
        scan::{cache::CACHE_FILENAME, ScanRequest, Scanner, ScannerConfig},
        types::RunContext,
    };
    use std::{collections::BTreeMap, fs};

    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    fs::create_dir(&work).unwrap();
    fs::create_dir(root.path().join("config")).unwrap();
    fs::write(
        root.path().join("config/settings.yaml"),
        "paths:\n  work_dir: work\narchive:\n  allow_work_dir_for_model: true\n",
    )
    .unwrap();
    let config = AppConfig::load_with_env(root.path(), None, &BTreeMap::new()).unwrap();
    let clock = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let app = App::open(config, clock).unwrap();
    let context =
        RunContext::new("1".repeat(32), clock, clock.date_naive(), String::new()).unwrap();
    for i in 0..8 {
        fs::write(
            work.join(format!("项目{i}.md")),
            format!("项目{i} 金额 120 元，尚未批准。"),
        )
        .unwrap();
    }
    let mut reply = None;
    let mut expected = None;
    for workers in [1, 2, 4, 8] {
        let scanner = Scanner::open(ScannerConfig {
            work_dir: work.clone(),
            scan_db_path: root
                .path()
                .join(format!("cache-{workers}"))
                .join(CACHE_FILENAME),
            scanner_settings: serde_json::from_value(json!({"max_workers":workers})).unwrap(),
            pdf_worker_path: app.config.pdf_worker_path.clone(),
        })
        .unwrap();
        for _ in 0..2 {
            let scan = scanner
                .build_context_at(
                    &ScanRequest {
                        start_date: "1970-01-01".parse().unwrap(),
                        end_date: "2099-12-31".parse().unwrap(),
                        utc_window: None,
                    },
                    clock,
                )
                .unwrap();
            let selection =
                select_files(&app.config, &context.run_id, Selection::default(), scan).unwrap();
            assert_eq!(selection.materials.len(), 8);
            let items = reply.get_or_insert_with(|| json!([{
                    "title":"核对金额","text":"金额 120 元，尚未批准。","kind":"attention",
                    "statement_kind":"observed","source_ids":[selection.materials[0].source.source_id]
                }]));
            let input = new_input(&app, context.clone(), selection).unwrap();
            let output = PersonalOutput {
                items: serde_json::from_value(items.clone()).unwrap(),
                omitted: 0,
                compaction_error: None,
            };
            let mut report = input.report("work", Some(Ok(output)));
            let summary = input.render_output(&mut report).unwrap();
            report.validate_output(&summary).unwrap();
            let attachment = report.evidence_attachment.unwrap().markdown;
            assert!(summary.contains("120 元") && attachment.contains("项目7"));
            let files = (summary, attachment);
            assert_eq!(expected.get_or_insert_with(|| files.clone()), &files);
        }
    }
}

#[test]
fn short_text_audit_merges_continuous_windows_and_preserves_internal_gaps() {
    let text = "甲\n乙";
    let range = |unit, start, end| SourceRange::new(unit, start, end, None);
    let byte = |a, b| range(SourceRangeUnit::Byte, a, b);
    let chars = |a, b| range(SourceRangeUnit::TextChar, a, b);
    let blocks = |reads: Vec<SourceRange>, omitted: Vec<SourceRange>| {
        let mut source = ReportSource::user(text, chrono::Utc::now());
        source.extension = Some(".md".into());
        let units: Vec<_> = [(0, byte(0, 3)), (2, byte(9, 12))]
            .into_iter()
            .map(|(start, range)| ContentUnit {
                unit_id: format!("u{start}"),
                kind: ContentUnitKind::Text,
                text_start: start,
                text_end: start + 1,
                ranges: vec![range],
            })
            .collect();
        let excerpt = AllocatedExcerpt {
            text: text.to_owned(),
            chars: text.chars().count(),
            blocks: [1, 2]
                .into_iter()
                .map(|end| ExcerptBlock {
                    end,
                    inherited: Vec::new(),
                })
                .collect(),
            audit: Some(ParsedContentAudit::default()),
            units: Some(units),
            read_ranges: Some(reads),
            omitted_ranges: omitted,
            ..Default::default()
        };
        materials(source, &excerpt, Path::new("fixture.md"), "fixture").unwrap()
    };
    let full = vec![byte(3, 9), byte(0, 9), chars(0, 4), byte(9, 12)];
    assert_eq!(blocks(full.clone(), vec![]).len(), 1);
    assert_eq!(blocks(full.clone(), vec![byte(12, 15)]).len(), 1);
    assert_eq!(blocks(vec![byte(9, 12), byte(0, 3)], vec![]).len(), 2);
    let internal = blocks(full, vec![byte(3, 9)]);
    assert_eq!(internal.len(), 2);
    assert_eq!(
        internal[0].source.coverage_limits["evidence_audit"]["omitted_ranges"],
        json!([byte(3, 9)])
    );
    for field in ["read_ranges", "omitted_ranges"] {
        assert!(internal[1].source.coverage_limits["evidence_audit"]
            .get(field)
            .is_none());
    }
}
