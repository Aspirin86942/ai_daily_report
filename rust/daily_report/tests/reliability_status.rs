#[cfg(any(windows, unix))]
#[path = "../../test_support/redirect.rs"]
pub mod redirect;

use ai_daily_report::{config::AppConfig, operations};
use chrono::Utc;
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs};

fn fixture() -> (tempfile::TempDir, AppConfig) {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("config")).unwrap();
    fs::write(
        dir.path().join("config/settings.yaml"),
        "paths:\n  work_dir: work\n",
    )
    .unwrap();
    let config = AppConfig::load_with_env(dir.path(), None, &BTreeMap::new()).unwrap();
    (dir, config)
}

#[test]
fn scheduled_results_keep_execution_material_and_publication_separate() {
    let (_dir, config) = fixture();
    let cases = [
        (
            "health",
            json!({"status":"warning","checks":[{"level":"ok","code":"HEALTHY"},{"level":"warning","code":"HISTORICAL_REPORT_ATTENTION"}]}),
            "warning",
            "succeeded",
            "unknown",
            "not_applicable",
        ),
        (
            "daily",
            json!({"action":"published","quality":"partial","target_date":"2026-10-18","reason_codes":["MODEL_INPUT_BOUNDED"]}),
            "succeeded",
            "succeeded",
            "partial",
            "published",
        ),
        (
            "daily",
            json!({"action":"skipped","reason":"already_running"}),
            "skipped",
            "skipped",
            "unknown",
            "not_published",
        ),
    ];
    for (kind, value, _, _, _, _) in &cases {
        operations::append_scheduled_log(
            &config,
            kind,
            1,
            None,
            Some("2026-10-18"),
            &Ok(value.clone()),
        )
        .unwrap();
    }
    let events = log_events(&config.paths.log_dir.join("personal"));
    assert_eq!(events.len(), cases.len());
    for (event, (_, _, status, execution, materials, publication)) in events.iter().zip(cases) {
        assert_eq!(event["status"], status);
        assert_eq!(event["execution_status"], execution);
        assert_eq!(event["material_status"], materials);
        assert_eq!(event["publication_status"], publication);
    }
    assert!(events
        .iter()
        .all(|event| event.get("queued").is_none() && event.get("pending_changes").is_none()));
    assert_eq!(events[1]["reason_codes"], json!(["MODEL_INPUT_BOUNDED"]));
    assert_eq!(
        events[0]["reason_codes"],
        json!(["HISTORICAL_REPORT_ATTENTION"])
    );
    assert_eq!(events[2]["reason"], "already_running");
    assert_eq!(events[2]["model_calls"], 0);
    assert_eq!(events[2]["target_date"], "2026-10-18");
}

fn log_events(root: &std::path::Path) -> Vec<Value> {
    let mut files: Vec<_> = fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    files.sort();
    let mut events = vec![];
    for file in files {
        for line in fs::read_to_string(file).unwrap().lines() {
            events.push(serde_json::from_str(line).unwrap());
        }
    }
    events
}

#[test]
fn scheduled_failures_preserve_retry_and_missing_phase_without_creating_a_database() {
    use ai_daily_report::{config::ReportProfile, ReportError};
    let (_dir, mut config) = fixture();
    for (profile, folder, length) in [
        (ReportProfile::Personal, "personal", 512),
        (ReportProfile::Evidence, "", 513),
    ] {
        config.report.profile = profile;
        let failed = Err(ReportError::new("MODEL_TIMEOUT", "𠮷".repeat(513)));
        operations::append_scheduled_log(&config, "daily", 9, Some("absent"), None, &failed)
            .unwrap();
        let events = log_events(&config.paths.log_dir.join(folder));
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event["phase"], "unknown");
        assert_eq!(event["publication_status"], "unknown");
        assert_eq!(event["reason_codes"], json!(["MODEL_TIMEOUT"]));
        assert_eq!(event["error_code"], "MODEL_TIMEOUT");
        assert_eq!(event["message"], "𠮷".repeat(length));
        assert_eq!(event["retryable"], true);
        assert!(!config.reports_db_path().exists());
    }
}

#[test]
fn unreadable_history_blocks_daily_verification_but_preserves_the_original_log_error() {
    let (dir, config) = fixture();
    fs::write(dir.path().join("ai-daily-report.exe"), b"task fixture").unwrap();
    let path = config.reports_db_path();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let malformed = b"not a database";
    fs::write(&path, malformed).unwrap();
    let plan = |kind| operations::task_plan_kind(&config, "S-1-5-21-123", Utc::now(), kind);
    assert_eq!(plan("daily").unwrap_err().code, "REPORT_DATABASE_FAILED");
    assert_eq!(plan("health").unwrap()["model_check_verified"], false);

    let failure = Err(ai_daily_report::ReportError::new(
        "MODEL_TIMEOUT",
        "原始失败",
    ));
    for run in [Some("missing"), None] {
        operations::append_scheduled_log(&config, "daily", 1, run, None, &failure).unwrap();
    }
    let events = log_events(&config.paths.log_dir.join("personal"));
    assert_eq!(events.len(), 2);
    for event in events {
        assert_eq!(event["phase"], "unknown");
        assert_eq!(event["error_code"], "MODEL_TIMEOUT");
        assert_eq!(event["message"], "原始失败");
    }
    assert_eq!(fs::read(&path).unwrap(), malformed);
}

#[test]
#[cfg(any(windows, unix))]
fn redirected_task_history_is_rejected_without_logging_phase_or_modifying_target() {
    let (dir, mut config) = fixture();
    fs::write(dir.path().join("ai-daily-report.exe"), b"task fixture").unwrap();
    let real = dir.path().join("real");
    fs::create_dir(&real).unwrap();
    config.paths.db_dir = dir.path().join("link");
    let target = real.join(config.reports_db_path().file_name().unwrap());
    let conn = rusqlite::Connection::open(&target).unwrap();
    let run_id = "a".repeat(32);
    conn.execute_batch("CREATE TABLE report_runs(run_id TEXT,phase TEXT)")
        .unwrap();
    conn.execute("INSERT INTO report_runs VALUES(?1,'prepared')", [&run_id])
        .unwrap();
    drop(conn);
    let original = fs::read(&target).unwrap();
    redirect::link_directory(&real, &config.paths.db_dir);

    let error = operations::task_plan(&config, "S-1-5-21-123", Utc::now()).unwrap_err();
    assert_eq!(error.code, "DATABASE_PATH_REDIRECTED");
    let failure = Err(ai_daily_report::ReportError::new(
        "MODEL_TIMEOUT",
        "原始失败",
    ));
    operations::append_scheduled_log(&config, "daily", 1, Some(&run_id), None, &failure).unwrap();
    let events = log_events(&config.paths.log_dir.join("personal"));
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["error_code"], "MODEL_TIMEOUT");
    assert_eq!(events[0]["phase"], "unknown");
    assert_eq!(fs::read(target).unwrap(), original);
    assert_eq!(fs::read_dir(real).unwrap().count(), 1);
}

#[test]
fn daily_task_limit_includes_time_to_save_status() {
    let (dir, mut config) = fixture();
    fs::write(dir.path().join("ai-daily-report.exe"), b"task fixture").unwrap();
    assert_eq!(config.recovery.run_budget_seconds, 300);
    config.schedule.execution_limit_minutes = 5;
    assert_eq!(
        operations::task_plan(&config, "S-1-5-21-123", Utc::now())
            .unwrap_err()
            .code,
        "TASK_RUNTIME_LIMIT_TOO_SHORT"
    );
    config.schedule.execution_limit_minutes = 6;
    operations::task_plan(&config, "S-1-5-21-123", Utc::now()).unwrap();
}

#[test]
fn collection_commands_and_task_kinds_are_retired() {
    use ai_daily_report::cli::Cli;
    use clap::Parser;
    for args in [
        vec!["app", "collect"],
        vec!["app", "archive", "drain"],
        vec!["app", "archive", "retry", "--version", "old"],
        vec!["app", "archive", "activate-schedule"],
        vec!["app", "daily", "--source", "archive"],
    ] {
        assert!(Cli::try_parse_from(args).is_err());
    }
    let (_dir, config) = fixture();
    for kind in ["collect", "parse"] {
        assert!(Cli::try_parse_from([
            "app",
            "task",
            "plan",
            "--kind",
            kind,
            "--sid",
            "S-1-5-21-123"
        ])
        .is_err());
        assert_eq!(
            operations::task_plan_kind(&config, "S-1-5-21-123", Utc::now(), kind)
                .unwrap_err()
                .code,
            "TASK_KIND_INVALID"
        );
    }
    assert_eq!(
        serde_json::from_str::<ai_daily_report::types::ReportSource>("\"archive\"").unwrap(),
        ai_daily_report::types::ReportSource::Archive
    );
}
