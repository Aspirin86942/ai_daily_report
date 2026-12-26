use ai_daily_report::{
    config::{AppConfig, ReportProfile},
    reports::{
        data::ReportSource,
        personal::{
            ItemKind, Material, PersonalItem, PersonalReport, Selection, StatementKind, TEMPLATE,
        },
    },
    types::{parse_date, RunContext},
};
use chrono::{TimeZone, Utc};
use std::{collections::BTreeMap, fs};

fn sample() -> PersonalReport {
    let now = Utc.with_ymd_and_hms(2026, 10, 20, 1, 0, 0).unwrap();
    let context = RunContext::new(
        "a".repeat(32),
        now,
        parse_date("2026-10-19").unwrap(),
        "test".into(),
    )
    .unwrap();
    let text = "金额由 100 调整为 120，仍待审批；条件通过后生效，截止日期未确认。";
    let mut selection = Selection::default();
    selection.summary.selected_chars = text.chars().count();
    selection.materials.push(Material {
        source: ReportSource::user(text, now),
        text: text.into(),
        evidence: vec![],
        priority: 0,
    });
    selection.validate().unwrap();
    let mut report = PersonalReport::from_selection(&context, "work", &selection);
    report.items.push(PersonalItem {
        title: "金额调整待审批".into(),
        text: text.into(),
        kind: ItemKind::Attention,
        statement_kind: StatementKind::UserStatement,
        source_ids: vec!["user_input".into()],
    });
    report
}

#[test]
fn source_status_preserves_wire_values_and_legacy_excerpt_eligibility() {
    let mut source = ReportSource::user("补充", Utc::now());
    assert_eq!(source.parse_status, "success");
    assert_eq!(
        source.coverage_limits["evidence_audit"]["primary_status"],
        "usable_excerpt"
    );
    for label in [
        "success",
        "error",
        "timeout",
        "not_parsed",
        "Success",
        "",
        " success",
        "unknown",
    ] {
        source.parse_status = label.to_owned();
        let wire = serde_json::to_value(&source).unwrap();
        assert_eq!(wire["parse_status"], label);
        let saved: ReportSource = serde_json::from_value(wire).unwrap();
        if matches!(label, "success" | "error" | "timeout" | "not_parsed") {
            saved.validate().unwrap();
        } else {
            assert_eq!(saved.validate().unwrap_err().code, "REPORT_SOURCE_INVALID");
        }
        assert_eq!(saved.usable(), label == "success");
    }
    source.parse_status = "success".into();
    source.coverage_limits = serde_json::json!({});
    assert!(source.usable());
    for status in ["empty_excerpt", "parse_failed", "not_parsed", "unknown"] {
        source.coverage_limits["evidence_audit"]["primary_status"] = status.into();
        assert!(!source.usable());
    }
    source.coverage_limits["evidence_audit"]["primary_status"] = serde_json::Value::Null;
    assert!(source.usable());
    source.content_sha256 = None;
    assert!(!source.usable());
    assert!(!ReportSource::user("", Utc::now()).usable());
}

#[test]
fn source_identity_binds_kind_id_and_path_without_changing_wire_fields() {
    let user = ReportSource::user("补充", Utc::now());
    let wire = serde_json::to_value(&user).unwrap();
    assert_eq!(wire["source_kind"], "user_statement");
    assert_eq!(wire["source_id"], "user_input");
    assert_eq!(wire.get("relative_path"), Some(&serde_json::Value::Null));
    let file_id = format!("src_{}", "a".repeat(64));
    let path = Some("目录/A.txt");
    for (kind, id, relative, valid) in [
        ("user_statement", "user_input", None, true),
        ("user_statement", "user_input", path, false),
        ("user_statement", file_id.as_str(), None, false),
        ("file", "user_input", path, false),
        ("file", &file_id, path, true),
        ("file", &file_id, None, false),
        ("file", &file_id, Some("../文件"), false),
        ("file", &file_id[..file_id.len() - 1], path, false),
        ("file", &format!("src_{}", "A".repeat(64)), path, false),
        ("file", &file_id.replace("src_", "doc_"), path, false),
        ("unknown", &file_id, path, false),
    ] {
        let mut source = user.clone();
        source.source_kind = kind.into();
        source.source_id = id.into();
        source.relative_path = relative.map(str::to_owned);
        let result = source.validate();
        assert_eq!(result.is_ok(), valid, "{kind}/{id} {relative:?}");
        if let Err(error) = result {
            assert_eq!(error.code, "REPORT_SOURCE_INVALID");
        }
        let json = serde_json::to_string(&source).unwrap();
        assert_eq!(serde_json::from_str::<ReportSource>(&json).unwrap(), source);
    }
}

#[test]
fn user_material_keeps_conditions_and_renders_independent_evidence() {
    let report = sample();
    report.validate().unwrap();
    let body = report.render(TEMPLATE).unwrap();
    for text in [
        "100",
        "120",
        "仍待审批",
        "条件通过后生效",
        "截止日期未确认",
        "用户补充",
        "查看依据",
    ] {
        assert!(body.contains(text), "{text}");
    }
    assert!(!body.contains('\r'));
    assert!(!body.contains("## 用户补充原文"));
    let attachment = report.render_attachment(TEMPLATE).unwrap().unwrap();
    assert!(body.contains(&attachment.link(&report.date)));
    assert!(attachment.markdown.contains("## 用户补充原文"));
    assert!(attachment.markdown.contains("S001"));
    assert!(attachment.markdown.contains("id=\"item-1\""));
    assert!(attachment.markdown.contains(&report.user_notes));
    attachment.validate().unwrap();
}

#[test]
fn repeated_gap_messages_merge_without_losing_their_source_locations() {
    use ai_daily_report::reports::data::CoverageGap;
    let mut report = sample();
    for index in 0..31 {
        let mut gap = CoverageGap::new(
            "BEFORE_MISSING",
            "selection",
            Some(&format!("source-{index}")),
            "缺少目标日前的可用版本，本次读取不能认定为新增成果。",
        );
        gap.relative_path = Some(format!("folder/file-{index}.xlsx"));
        report.gaps.push(gap);
    }
    report.gaps.push(CoverageGap::new(
        "READ_FAILED",
        "read",
        None,
        "部分材料读取失败。",
    ));
    let body = report.render(TEMPLATE).unwrap();
    assert_eq!(body.matches("缺少目标日前的可用版本").count(), 1);
    assert!(body.contains("合并 31 条记录"));
    assert!(body.contains("部分材料读取失败。"));
    let attachment = report.render_attachment(TEMPLATE).unwrap().unwrap();
    assert_eq!(
        attachment
            .markdown
            .matches("缺少目标日前的可用版本")
            .count(),
        1
    );
    for index in 0..31 {
        assert!(attachment
            .markdown
            .contains(&format!("folder/file-{index}.xlsx")));
    }
    assert_eq!(report.gaps.len(), 32);
}

#[test]
fn extended_limits_preserve_legacy_reports_and_preview_has_local_evidence() {
    use ai_daily_report::reports::personal::{body_chars, MAX_SUMMARY_CHARS_EXTENDED};
    let mut report = sample();
    report.items[0].text = "中🦀".repeat(290);
    report.evidence_attachment = report.render_attachment(TEMPLATE).unwrap();
    assert!(body_chars(&report.items) <= MAX_SUMMARY_CHARS_EXTENDED);
    report.validate().unwrap();
    let preview = report.render_preview(TEMPLATE).unwrap();
    assert!(preview.contains("[查看依据](#item-1)"));
    assert!(preview.contains("id=\"item-1\""));
    assert!(preview.contains("## 用户补充原文"));
    assert!(!preview.contains("attachments/"));
    report.items[0]
        .text
        .push_str(&"字".repeat(MAX_SUMMARY_CHARS_EXTENDED));
    assert!(body_chars(&report.items) > MAX_SUMMARY_CHARS_EXTENDED);
    assert!(report.validate().is_err());
    report.evidence_attachment = None;
    report.items[0].text = "中🦀".repeat(290);
    report.validate().unwrap();
    let legacy = serde_json::to_value(&report).unwrap();
    assert!(legacy.get("evidence_attachment").is_none());
    serde_json::from_value::<PersonalReport>(legacy)
        .unwrap()
        .validate()
        .unwrap();
    assert!(report
        .render_attachment("# {{ date }}\n{{ user_notes }}")
        .unwrap()
        .is_none());

    let mut report = sample();
    report.items = vec![report.items[0].clone(); 6];
    report.validate().unwrap();
    report.evidence_attachment = report.render_attachment(TEMPLATE).unwrap();
    assert!(report.validate().is_err());
}

#[test]
fn attached_evidence_rejects_tampering() {
    let mut report = sample();
    report.evidence_attachment = report.render_attachment(TEMPLATE).unwrap();
    report.validate().unwrap();
    report
        .evidence_attachment
        .as_mut()
        .unwrap()
        .markdown
        .push_str("篡改");
    assert!(report.validate().is_err());
}

#[test]
fn rejects_unknown_sources_false_confirmation_and_tampered_text() {
    let mut report = sample();
    report.items[0].source_ids.push("missing".into());
    assert!(report.validate().is_err());
    let mut report = sample();
    report.items[0].statement_kind = StatementKind::Observed;
    assert!(report.validate().is_err());
    let mut report = sample();
    report.user_notes = "已完成审批".into();
    assert!(report.validate().is_err());
    let mut report = sample();
    report.quality = "no_changes".into();
    assert!(report.validate().is_err());
}

#[test]
fn enforces_unicode_body_item_count_and_dates() {
    let mut report = sample();
    report.items = vec![report.items[0].clone(); 11];
    assert!(report.validate().is_err());
    let mut report = sample();
    report.items[0].text = "中🦀".repeat(751);
    assert!(report.validate().is_err());
    let mut report = sample();
    report.window_end_utc = report.window_start_utc.clone();
    assert!(report.validate().is_err());
}

#[test]
fn evidence_profile_preserves_old_serialization_and_fingerprints() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("config")).unwrap();
    let path = dir.path().join("config/settings.yaml");
    fs::write(
        &path,
        "paths:\n  work_dir: work\nreport:\n  profile: evidence\n",
    )
    .unwrap();
    let old = AppConfig::load_with_env(dir.path(), None, &BTreeMap::new()).unwrap();
    assert_eq!(old.report.profile, ReportProfile::Evidence);
    assert!(serde_json::to_value(&old.report)
        .unwrap()
        .get("profile")
        .is_none());
    fs::write(
        &path,
        "paths:\n  work_dir: work\nreport:\n  profile: evidence\n",
    )
    .unwrap();
    let explicit = AppConfig::load_with_env(dir.path(), None, &BTreeMap::new()).unwrap();
    assert_eq!(
        old.fingerprint(true).unwrap(),
        explicit.fingerprint(true).unwrap()
    );
    fs::write(
        path,
        "paths:\n  work_dir: work\nreport:\n  profile: personal\n",
    )
    .unwrap();
    let personal = AppConfig::load_with_env(dir.path(), None, &BTreeMap::new()).unwrap();
    assert_eq!(personal.report.profile, ReportProfile::Personal);
    assert_ne!(
        old.fingerprint(true).unwrap(),
        personal.fingerprint(true).unwrap()
    );
}
