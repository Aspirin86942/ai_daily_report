use ai_daily_report::{config::AppConfig, health, store::Store};
use chrono::{DateTime, Utc};
use std::{collections::BTreeMap, fs};

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-10-18T03:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn setup() -> (tempfile::TempDir, AppConfig) {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("config")).unwrap();
    fs::create_dir_all(dir.path().join("work")).unwrap();
    let work = dir
        .path()
        .join("work")
        .display()
        .to_string()
        .replace('\\', "/");
    let data = dir
        .path()
        .join("data")
        .display()
        .to_string()
        .replace('\\', "/");
    fs::write(
        dir.path().join("config/settings.yaml"),
        format!("paths:\n  work_dir: '{work}'\n  data_dir: '{data}'\n  reports_dir: '{data}/reports'\n  db_dir: '{data}/db'\n  log_dir: '{data}/logs'\n"),
    )
    .unwrap();
    let config = AppConfig::load_with_env(dir.path(), None, &BTreeMap::new()).unwrap();
    fs::create_dir_all(&config.paths.db_dir).unwrap();
    fs::create_dir_all(&config.paths.log_dir).unwrap();
    Store::open(&config.paths.db_dir.join("reports.sqlite3"), now()).unwrap();
    (dir, config)
}

#[test]
fn health_reports_error_when_daily_report_is_missing() {
    let (_dir, config) = setup();
    let report = health::check(
        &config,
        chrono::NaiveDate::from_ymd_opt(2026, 10, 17).unwrap(),
        now(),
    )
    .unwrap();
    assert_eq!(report.status, "unhealthy");
    assert!(report
        .checks
        .iter()
        .any(|check| check.code == "REPORT_NOT_PUBLISHED" && check.level == "error"));
    assert_eq!(health::exit_code(&report), 2);
}

#[test]
fn health_reports_database_failures_as_unhealthy() {
    let (dir, config) = setup();
    fs::write(
        config.paths.db_dir.join("reports.sqlite3"),
        b"not a database",
    )
    .unwrap();
    let report = health::check(
        &config,
        chrono::NaiveDate::from_ymd_opt(2026, 10, 17).unwrap(),
        now(),
    )
    .unwrap();
    assert_eq!(report.status, "unhealthy");
    assert!(report
        .checks
        .iter()
        .any(|check| check.code == "DATABASE_INTEGRITY" && check.level == "error"));
    let _ = dir;
}

#[test]
fn health_reports_empty_database_as_unhealthy() {
    let (_dir, config) = setup();
    fs::write(config.paths.db_dir.join("reports.sqlite3"), b"").unwrap();
    let report = health::check(
        &config,
        chrono::NaiveDate::from_ymd_opt(2026, 10, 17).unwrap(),
        now(),
    )
    .unwrap();
    assert_eq!(report.status, "unhealthy");
    assert!(report
        .checks
        .iter()
        .any(|check| check.code == "DATABASE_INTEGRITY" && check.level == "error"));
    assert_eq!(health::exit_code(&report), 2);
}

fn insert_run(
    config: &AppConfig,
    id: &str,
    target_date: &str,
    status: &str,
    phase: &str,
    at: &str,
) {
    let connection =
        rusqlite::Connection::open(config.paths.db_dir.join("reports.sqlite3")).unwrap();
    connection
        .execute(
            "INSERT INTO report_runs(run_id,scope_id,target_date,timezone,run_kind,context_json,config_fingerprint,generation_id,phase,status,created_at,updated_at) VALUES (?1,'personal_work',?2,'Asia/Shanghai','report','{}','fp',?3,?4,?5,?6,?6)",
            rusqlite::params![id, target_date, format!("g{id}"), phase, status, at],
        )
        .unwrap();
}

fn attention(config: &AppConfig, target: &str) -> health::HealthCheck {
    let report = health::check(
        config,
        chrono::NaiveDate::parse_from_str(target, "%Y-%m-%d").unwrap(),
        now(),
    )
    .unwrap();
    report
        .checks
        .into_iter()
        .find(|check| check.code == "RUN_ATTENTION")
        .expect("RUN_ATTENTION 检查必须存在")
}

#[test]
fn task_names_only_include_supported_tasks() {
    let (_dir, config) = setup();
    let report = health::check(
        &config,
        chrono::NaiveDate::from_ymd_opt(2026, 10, 17).unwrap(),
        now(),
    )
    .unwrap();
    let name = &config.schedule.task_name;
    assert_eq!(report.task_names.daily, *name);
    assert_eq!(report.task_names.health, format!("{name} Health"));
}

fn check_at(config: &AppConfig, target: &str, at: &str) -> health::HealthReport {
    health::check(
        config,
        chrono::NaiveDate::parse_from_str(target, "%Y-%m-%d").unwrap(),
        DateTime::parse_from_rfc3339(at)
            .unwrap()
            .with_timezone(&Utc),
    )
    .unwrap()
}

fn historical(report: &health::HealthReport) -> &health::HealthCheck {
    report
        .checks
        .iter()
        .find(|check| check.code == "HISTORICAL_REPORT_ATTENTION")
        .unwrap()
}

#[test]
fn missing_report_waits_for_schedule_and_budget_then_alerts() {
    let (_dir, mut config) = setup();
    config.schedule.local_time = "09:00".into();
    for at in [
        "2026-10-18T00:50:00Z",
        "2026-10-18T01:00:00Z",
        "2026-10-18T01:04:59Z",
    ] {
        let result = check_at(&config, "2026-10-17", at);
        assert!(
            result
                .checks
                .iter()
                .any(|c| c.code == "REPORT_NOT_DUE" && c.level == "ok"),
            "{result:?}"
        );
        assert!(!result
            .checks
            .iter()
            .any(|c| c.code == "REPORT_NOT_PUBLISHED" && c.level == "error"));
    }
    let result = check_at(&config, "2026-10-17", "2026-10-18T01:05:00Z");
    assert!(result
        .checks
        .iter()
        .any(|c| c.code == "REPORT_NOT_PUBLISHED" && c.level == "error"));
}

#[test]
fn report_deadline_uses_configured_shanghai_time_across_midnight() {
    let (_dir, mut config) = setup();
    config.schedule.local_time = "23:59".into();
    let before = check_at(&config, "2026-10-17", "2026-10-18T16:03:59Z");
    assert!(before.checks.iter().any(|c| c.code == "REPORT_NOT_DUE"));
    let after = check_at(&config, "2026-10-17", "2026-10-18T16:04:00Z");
    assert!(after
        .checks
        .iter()
        .any(|c| c.code == "REPORT_NOT_PUBLISHED" && c.level == "error"));
}

#[test]
fn late_catchup_has_a_bounded_running_window_in_every_phase() {
    for phase in [
        "created",
        "scanning",
        "prepared",
        "generating",
        "db_committed",
    ] {
        let (_dir, config) = setup();
        insert_run(
            &config,
            "catchup",
            "2026-10-17",
            "running",
            phase,
            "2026-10-18T02:58:00Z",
        );
        Store::open(&config.paths.db_dir.join("reports.sqlite3"), now())
            .unwrap()
            .register_personal_run("catchup")
            .unwrap();
        let during = check_at(&config, "2026-10-17", "2026-10-18T03:00:00Z");
        assert!(
            during
                .checks
                .iter()
                .any(|c| c.code == "REPORT_IN_PROGRESS" && c.level == "ok"),
            "{phase}: {during:?}"
        );
        let attention = during
            .checks
            .iter()
            .find(|c| c.code == "RUN_ATTENTION")
            .unwrap();
        assert_eq!(attention.level, "ok", "{phase}: {attention:?}");
        assert_eq!(attention.evidence["active"], 1);
        assert_eq!(historical(&during).level, "ok");
        let expired = check_at(&config, "2026-10-17", "2026-10-18T03:03:00Z");
        assert!(
            expired
                .checks
                .iter()
                .any(|c| c.code == "REPORT_NOT_PUBLISHED" && c.level == "error"),
            "{phase}: {expired:?}"
        );
        let history = historical(&expired);
        assert_eq!(history.level, "error");
        let issue = &history.evidence["reports"][0];
        assert_eq!(issue["run_id"], "catchup");
        assert_eq!(
            issue["reason_codes"],
            serde_json::json!(["REPORT_NOT_PUBLISHED"])
        );
    }
}

#[test]
fn active_retry_keeps_the_failure_before_and_after_compaction_until_publication() {
    let (dir, config) = setup();
    let store = Store::open(&config.reports_db_path(), now()).unwrap();
    let day = "2026-09-01";
    insert_run(
        &config,
        "original",
        day,
        "failed",
        "prepared",
        "2026-09-02T01:00:00Z",
    );
    store.register_personal_run("original").unwrap();
    store
        .fail("original", "MODEL_TIMEOUT", false, now())
        .unwrap();
    insert_run(
        &config,
        "retry",
        day,
        "running",
        "scanning",
        "2026-10-18T02:59:00Z",
    );
    store.register_personal_run("retry").unwrap();
    let before = check_at(&config, day, "2026-10-18T03:00:00Z");
    assert_eq!(
        historical(&before).evidence["reports"][0]["run_id"],
        "original"
    );
    store.compact_personal(now(), dir.path()).unwrap();
    assert!(store.get("original").is_err());
    let outstanding = ai_daily_report::personal_recovery::issues(
        &store.connection().unwrap(),
        "personal_work",
        now(),
    )
    .unwrap();
    assert_eq!(outstanding.len(), 1);
    assert_eq!(outstanding[0].run_id, "original");
    let check = || check_at(&config, day, "2026-10-18T03:00:00Z");
    let result = check();
    let prior = historical(&result);
    assert_eq!(prior.level, "error");
    assert_eq!(prior.evidence["reports"].as_array().unwrap().len(), 1);
    assert_eq!(prior.evidence["reports"][0]["run_id"], "original");
    assert_eq!(
        prior.evidence["reports"][0]["reason_codes"],
        serde_json::json!(["MODEL_TIMEOUT"])
    );
    let db = store.connection().unwrap();
    db.execute("UPDATE report_runs SET phase='published',status='succeeded',report_json='{}' WHERE run_id='retry'", []).unwrap();
    db.execute("INSERT INTO daily_reports(date,completed_work,work_summary,next_plan,raw_json,current_run_id) VALUES(?,'','','','{}','retry')", [day]).unwrap();
    assert_eq!(historical(&check()).level, "ok");
}

#[test]
fn historical_attention_keeps_a_different_failed_run_for_the_same_date() {
    let (_dir, config) = setup();
    let store = Store::open(&config.paths.db_dir.join("reports.sqlite3"), now()).unwrap();
    let target = "2026-10-17";
    for (id, status, at) in [
        ("active", "running", "2026-10-18T02:58:00Z"),
        ("failed", "failed", "2026-10-18T02:59:00Z"),
    ] {
        insert_run(&config, id, target, status, "prepared", at);
        store.register_personal_run(id).unwrap();
    }
    let result = check_at(&config, target, "2026-10-18T03:00:00Z");
    let history = historical(&result);
    assert_eq!(history.level, "error");
    let issues = history.evidence["reports"].as_array().unwrap();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0]["run_id"], "failed");
    assert_eq!(
        issues[0]["reason_codes"],
        serde_json::json!(["REPORT_NOT_PUBLISHED"])
    );

    // A failed attempt that preceded the active retry still has its own run warning.
    store
        .connection()
        .unwrap()
        .execute(
            "UPDATE report_runs SET created_at='2026-10-18T02:57:00Z' WHERE run_id='failed'",
            [],
        )
        .unwrap();
    let attention = attention(&config, target);
    assert_eq!(attention.level, "warning");
    assert_eq!(attention.evidence["recent_failures"], 1);
    assert_eq!(attention.evidence["pending"], 1);
}

#[test]
fn historical_attention_keeps_a_model_error_on_an_active_staged_report() {
    let (_dir, config) = setup();
    let store = Store::open(&config.paths.db_dir.join("reports.sqlite3"), now()).unwrap();
    let target = "2026-10-17";
    insert_run(
        &config,
        "active",
        target,
        "running",
        "db_committed",
        "2026-10-18T02:58:00Z",
    );
    store.register_personal_run("active").unwrap();
    let partial = serde_json::json!({"schema_version":6,"quality":"partial","items":[],
        "gaps":[{"code":"MODEL_HTTP_ERROR"}]});
    store
        .connection()
        .unwrap()
        .execute(
            "UPDATE report_runs SET report_json=? WHERE run_id='active'",
            [partial.to_string()],
        )
        .unwrap();
    let result = check_at(&config, target, "2026-10-18T03:00:00Z");
    let history = historical(&result);
    assert_eq!(history.level, "error");
    let issue = &history.evidence["reports"][0];
    assert_eq!(issue["run_id"], "active");
    assert_eq!(
        issue["reason_codes"],
        serde_json::json!(["MODEL_HTTP_ERROR"])
    );
}

#[test]
fn active_run_does_not_hide_missing_older_report_or_failed_run() {
    let (_dir, config) = setup();
    insert_run(
        &config,
        "active",
        "2026-10-17",
        "running",
        "generating",
        "2026-10-18T02:58:00Z",
    );
    insert_run(
        &config,
        "failed",
        "2026-10-16",
        "failed",
        "prepared",
        "2026-10-18T02:59:00Z",
    );
    let result = check_at(&config, "2026-10-16", "2026-10-18T03:00:00Z");
    assert!(result
        .checks
        .iter()
        .any(|c| c.code == "REPORT_NOT_PUBLISHED" && c.level == "error"));
    let attention = result
        .checks
        .iter()
        .find(|c| c.code == "RUN_ATTENTION")
        .unwrap();
    assert_eq!(attention.level, "warning");
    assert_eq!(attention.evidence["pending"], 1);
    assert_eq!(attention.evidence["recent_failures"], 1);
}

#[test]
fn early_check_still_verifies_an_existing_publication() {
    let (_dir, config) = setup();
    insert_run(
        &config,
        "published",
        "2026-10-17",
        "succeeded",
        "published",
        "2026-10-18T00:00:00Z",
    );
    let connection =
        rusqlite::Connection::open(config.paths.db_dir.join("reports.sqlite3")).unwrap();
    connection
        .execute(
            "UPDATE report_runs SET expected_sha256='missing-file' WHERE run_id='published'",
            [],
        )
        .unwrap();
    let result = check_at(&config, "2026-10-17", "2026-10-18T00:50:00Z");
    assert!(result
        .checks
        .iter()
        .any(|c| c.code == "REPORT_HASH_MISMATCH" && c.level == "error"));
    assert!(!result.checks.iter().any(|c| c.code == "REPORT_NOT_DUE"));
}

#[test]
fn null_publication_pointer_does_not_claim_an_unlinked_run() {
    let (_dir, config) = setup();
    let date = "2026-10-17";
    insert_run(
        &config,
        "unlinked",
        date,
        "succeeded",
        "published",
        "2026-10-18T00:00:00Z",
    );
    let conn = rusqlite::Connection::open(config.paths.db_dir.join("reports.sqlite3")).unwrap();
    conn.execute("INSERT INTO daily_reports(date,completed_work,work_summary,next_plan,raw_json,current_run_id)
                  VALUES(?,'','','','{}',NULL)",[date]).unwrap();
    let result = check_at(&config, date, "2026-10-18T03:00:00Z");
    assert!(result
        .checks
        .iter()
        .any(|check| check.code == "REPORT_NOT_PUBLISHED" && check.level == "error"));
}

#[test]
fn invalid_or_future_run_time_does_not_suppress_alerts() {
    for at in ["invalid-time", "2026-10-18T04:00:00Z"] {
        let (_dir, config) = setup();
        insert_run(
            &config,
            "invalid-clock",
            "2026-10-17",
            "running",
            "generating",
            at,
        );
        let result = check_at(&config, "2026-10-17", "2026-10-18T03:00:00Z");
        assert!(result
            .checks
            .iter()
            .any(|c| c.code == "REPORT_NOT_PUBLISHED" && c.level == "error"));
        assert!(result
            .checks
            .iter()
            .any(|c| c.code == "RUN_ATTENTION" && c.level == "warning"));
    }
}

#[test]
fn run_attention_marks_failure_resolved_by_later_published_report() {
    let (_dir, config) = setup();
    insert_run(
        &config,
        "failed-1",
        "2026-10-17",
        "failed",
        "created",
        "2026-10-17T10:00:00+00:00",
    );
    insert_run(
        &config,
        "published-1",
        "2026-10-17",
        "succeeded",
        "published",
        "2026-10-17T12:00:00+00:00",
    );
    let check = attention(&config, "2026-10-17");
    assert_eq!(check.level, "ok", "{check:?}");
    assert_eq!(check.evidence["recent_failures"], 0, "{check:?}");
    assert_eq!(check.evidence["resolved_failures"], 1, "{check:?}");
    assert_eq!(check.evidence["pending"], 0, "{check:?}");
    assert_eq!(
        check.evidence["failures"].as_array().unwrap().len(),
        0,
        "{check:?}"
    );
}

#[test]
fn resolution_uses_instants_instead_of_timestamp_spelling() {
    let (_dir, config) = setup();
    let day = "2026-10-17";
    insert_run(
        &config,
        "fail",
        day,
        "failed",
        "generating",
        "2026-10-17T11:00:00+08:00",
    );
    insert_run(
        &config,
        "local",
        day,
        "succeeded",
        "published",
        "2026-10-17T12:00:00+10:00",
    );
    let db = rusqlite::Connection::open(config.reports_db_path()).unwrap();
    db.execute("INSERT INTO daily_reports(date,completed_work,work_summary,next_plan,raw_json,current_run_id)
                VALUES(?,'','','','{}','local')",[day]).unwrap();
    let check = attention(&config, day);
    assert_eq!(check.evidence["pending"], 1);
    assert_eq!(check.evidence["recent_failures"], 1);
    insert_run(
        &config,
        "utc",
        day,
        "succeeded",
        "published",
        "2026-10-17T03:00:00.000001Z",
    );
    db.execute(
        "UPDATE daily_reports SET current_run_id='utc' WHERE date=?",
        [day],
    )
    .unwrap();
    let check = attention(&config, day);
    assert_eq!(check.evidence["pending"], 0);
    assert_eq!(check.evidence["resolved_failures"], 1);
    assert_eq!(check.evidence["recent_failures"], 0);
}

#[test]
fn run_attention_keeps_unresolved_failure() {
    let (_dir, config) = setup();
    insert_run(
        &config,
        "failed-1",
        "2026-10-17",
        "failed",
        "created",
        "2026-10-17T10:00:00+00:00",
    );
    let check = attention(&config, "2026-10-17");
    assert_eq!(check.level, "warning", "{check:?}");
    assert_eq!(check.evidence["recent_failures"], 1, "{check:?}");
    assert_eq!(check.evidence["resolved_failures"], 0, "{check:?}");
}

#[test]
fn run_attention_keeps_failure_published_under_another_date() {
    let (_dir, config) = setup();
    insert_run(
        &config,
        "failed-1",
        "2026-10-17",
        "failed",
        "created",
        "2026-10-17T10:00:00+00:00",
    );
    // 另一个目标日的正式发布不能证明当天的失败已恢复。
    insert_run(
        &config,
        "published-other",
        "2026-10-16",
        "succeeded",
        "published",
        "2026-10-17T12:00:00+00:00",
    );
    let check = attention(&config, "2026-10-17");
    assert_eq!(check.level, "warning", "{check:?}");
    assert_eq!(check.evidence["recent_failures"], 1, "{check:?}");
    assert_eq!(check.evidence["resolved_failures"], 0, "{check:?}");
}

#[test]
fn run_attention_keeps_failure_newer_than_publish() {
    let (_dir, config) = setup();
    insert_run(
        &config,
        "published-1",
        "2026-10-17",
        "succeeded",
        "published",
        "2026-10-17T08:00:00+00:00",
    );
    insert_run(
        &config,
        "failed-later",
        "2026-10-17",
        "failed",
        "created",
        "2026-10-17T10:00:00+00:00",
    );
    let check = attention(&config, "2026-10-17");
    assert_eq!(check.level, "warning", "{check:?}");
    assert_eq!(check.evidence["recent_failures"], 1, "{check:?}");
    assert_eq!(check.evidence["resolved_failures"], 0, "{check:?}");
}

#[test]
fn run_attention_ignores_failures_older_than_24_hours() {
    let (_dir, config) = setup();
    insert_run(
        &config,
        "old-failure",
        "2026-10-15",
        "failed",
        "created",
        "2026-10-15T10:00:00+00:00",
    );
    let check = attention(&config, "2026-10-17");
    assert_eq!(check.level, "ok", "{check:?}");
    assert_eq!(check.evidence["recent_failures"], 0, "{check:?}");
    assert_eq!(check.evidence["resolved_failures"], 0, "{check:?}");
}

#[test]
fn run_attention_keeps_failure_resolved_only_by_a_preview() {
    let (_dir, config) = setup();
    insert_run(
        &config,
        "failed-1",
        "2026-10-17",
        "failed",
        "created",
        "2026-10-17T10:00:00+00:00",
    );
    // 仅预览（phase=preview）不算正式发布，不能把失败记为已恢复。
    insert_run(
        &config,
        "preview-1",
        "2026-10-17",
        "succeeded",
        "preview",
        "2026-10-17T12:00:00+00:00",
    );
    let check = attention(&config, "2026-10-17");
    assert_eq!(check.level, "warning", "{check:?}");
    assert_eq!(check.evidence["recent_failures"], 1, "{check:?}");
    assert_eq!(check.evidence["resolved_failures"], 0, "{check:?}");
}

#[test]
fn run_attention_keeps_historical_failure_record() {
    let (_dir, config) = setup();
    insert_run(
        &config,
        "failed-1",
        "2026-10-17",
        "failed",
        "created",
        "2026-10-17T10:00:00+00:00",
    );
    insert_run(
        &config,
        "published-1",
        "2026-10-17",
        "succeeded",
        "published",
        "2026-10-17T12:00:00+00:00",
    );
    let _ = attention(&config, "2026-10-17");
    // 健康巡检只读：被恢复的失败记录必须原样保留在库里。
    let connection =
        rusqlite::Connection::open(config.paths.db_dir.join("reports.sqlite3")).unwrap();
    let status: String = connection
        .query_row(
            "SELECT status FROM report_runs WHERE run_id='failed-1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(status, "failed");
    let published: i64 = connection
        .query_row(
            "SELECT count(*) FROM report_runs WHERE run_id='published-1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(published, 1);
}

#[test]
fn health_defers_quick_check_while_report_lock_is_held() {
    let (_dir, config) = setup();
    let reports_path = config.paths.db_dir.join("reports.sqlite3");
    let lock = ai_daily_report::infra::locking::ReportLock::acquire(
        &reports_path,
        &config.report.scope_id,
        std::time::Duration::from_secs(1),
    )
    .unwrap();
    let target = chrono::NaiveDate::from_ymd_opt(2026, 10, 17).unwrap();
    let report = health::check(&config, target, now()).unwrap();
    assert!(
        !report
            .checks
            .iter()
            .any(|check| check.code == "DATABASE_INTEGRITY"),
        "{report:?}"
    );
    assert!(
        report
            .checks
            .iter()
            .any(|check| check.code == "REPORT_NOT_PUBLISHED" && check.level == "error"),
        "{report:?}"
    );
    assert!(
        report
            .checks
            .iter()
            .any(|check| check.code == "RUN_ATTENTION" && check.level == "ok"),
        "{report:?}"
    );

    fs::write(&reports_path, b"not a database").unwrap();
    let corrupted = health::check(&config, target, now()).unwrap();
    assert!(
        corrupted
            .checks
            .iter()
            .any(|check| check.code == "DATABASE_INTEGRITY" && check.level == "error"),
        "{corrupted:?}"
    );
    drop(lock);
}

#[test]
fn health_yields_to_concurrent_writer_without_database_busy_error() {
    let (_dir, config) = setup();
    let reports_path = config.paths.db_dir.join("reports.sqlite3");
    let target = chrono::NaiveDate::from_ymd_opt(2026, 10, 17).unwrap();

    std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            for _ in 0..10 {
                let report = health::check(&config, target, now()).unwrap();
                assert!(
                    !report
                        .checks
                        .iter()
                        .any(|check| check.code == "DATABASE_INTEGRITY"),
                    "{report:?}"
                );
            }
        });
        let writer = scope.spawn(|| {
            for _ in 0..10 {
                let store = Store::open(&reports_path, now()).unwrap();
                let id = ai_daily_report::types::new_run_id();
                let context =
                    ai_daily_report::types::RunContext::new(id.clone(), now(), target, "fp".into())
                        .unwrap();
                store
                    .create_personal(&context, "report", &id, None, now())
                    .unwrap();
            }
        });
        reader.join().unwrap();
        writer.join().unwrap();
    });
}

#[test]
fn historical_attention_ignores_bounded_file_size_and_compaction_fallback_when_items_exist() {
    let (_dir, config) = setup();
    let store = Store::open(&config.paths.db_dir.join("reports.sqlite3"), now()).unwrap();
    let conn = store.connection().unwrap();

    for (date, run_id, code) in [
        ("2026-10-15", "run-size", "FILE_SIZE_LIMIT"),
        ("2026-10-16", "run-compact", "MODEL_COMPACTION_TOO_LONG"),
        ("2026-10-14", "run-quota", "MODEL_QUOTA_EXHAUSTED"),
    ] {
        insert_run(
            &config,
            run_id,
            date,
            "succeeded",
            "published",
            "2026-10-17T01:00:00Z",
        );
        store.register_personal_run(run_id).unwrap();
        let report_json = serde_json::json!({
            "schema_version": 6,
            "quality": "partial",
            "items": [{"title": "有效事项", "text": "摘要内容", "kind": "progress", "statement_kind": "observed", "source_ids": ["s1"]}],
            "gaps": [{"code": code}],
            "selection": {"observed_files": 1, "omissions": {}},
            "user_notes": "",
            "evidence_attachment": {"markdown": "x".repeat(4096), "sha256": "a".repeat(64)}
        });
        conn.execute(
            "UPDATE report_runs SET report_json=?1, quality='partial' WHERE run_id=?2",
            rusqlite::params![report_json.to_string(), run_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO daily_reports(date,completed_work,work_summary,next_plan,raw_json,schema_version,report_kind,current_run_id)
             VALUES (?1,'','','',?2,6,'personal_daily',?3)",
            rusqlite::params![date, report_json.to_string(), run_id],
        )
        .unwrap();
    }

    // Target day 2026-10-15 still reports REPORT_CONTENT_PARTIAL, while HISTORICAL_REPORT_ATTENTION
    // only retains 2026-10-14 (MODEL_QUOTA_EXHAUSTED) and excludes FILE_SIZE_LIMIT & MODEL_COMPACTION_TOO_LONG.
    let result = check_at(&config, "2026-10-15", "2026-10-18T03:00:00Z");
    assert!(result
        .checks
        .iter()
        .any(|c| c.code == "REPORT_CONTENT_PARTIAL" && c.level == "warning"));
    let history = historical(&result);
    assert_eq!(history.level, "warning");
    let reports = history.evidence["reports"].as_array().unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["target_date"], "2026-10-14");
    assert_eq!(
        reports[0]["reason_codes"],
        serde_json::json!(["MODEL_QUOTA_EXHAUSTED"])
    );
    assert_eq!(
        ai_daily_report::personal_recovery::reasons(&serde_json::json!({
            "schema_version": 6,
            "items": [{"title": "a"}],
            "gaps": [{"code": "FILE_SIZE_LIMIT"}, {"code": "MODEL_COMPACTION_TOO_LONG"}],
            "selection": {"observed_files": 1}
        })),
        Vec::<String>::new()
    );
}

#[test]
fn run_attention_handles_timezone_offsets_across_24h_cutoff_and_ignores_old_failures() {
    let (_dir, config) = setup();
    // now() is 2026-10-18T03:00:00Z; cutoff = 2026-10-17T03:00:00Z (= 2026-10-17T11:00:00+08:00).
    insert_run(
        &config,
        "old-fail",
        "2026-10-10",
        "failed",
        "created",
        "2026-10-10T01:00:00Z",
    );
    insert_run(
        &config,
        "just-before-cutoff-shanghai",
        "2026-10-16",
        "failed",
        "created",
        "2026-10-17T10:59:59+08:00",
    );
    insert_run(
        &config,
        "recent-shanghai",
        "2026-10-17",
        "failed",
        "created",
        "2026-10-17T11:05:00+08:00",
    );
    insert_run(
        &config,
        "recent-utc",
        "2026-10-17",
        "failed",
        "created",
        "2026-10-18T01:00:00+00:00",
    );
    let check = attention(&config, "2026-10-17");
    assert_eq!(check.level, "warning");
    assert_eq!(check.evidence["recent_failures"], 2);
    assert_eq!(
        check.evidence["failures"],
        serde_json::json!(["2026-10-17T11:05:00+08:00", "2026-10-18T01:00:00+00:00"])
    );
}
