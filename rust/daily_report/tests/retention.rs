use ai_daily_report::{
    config::AppConfig,
    maintenance::retention,
    run::App,
    snapshots::canonical_json,
    types::{new_run_id, RunContext},
};
use chrono::{DateTime, Utc};
use serde_json::json;
use std::{collections::BTreeMap, fs};
fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-10-15T03:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}
fn fixture() -> (tempfile::TempDir, App) {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("config")).unwrap();
    fs::write(
        dir.path().join("config/settings.yaml"),
        "paths:\n  work_dir: work\n",
    )
    .unwrap();
    let config = AppConfig::load_with_env(dir.path(), None, &BTreeMap::new()).unwrap();
    let app = App::open(config, now()).unwrap();
    (dir, app)
}
fn preview(
    app: &App,
    age: i64,
    reason: Option<&str>,
    payload: serde_json::Value,
) -> (String, std::path::PathBuf) {
    let date = ai_daily_report::types::parse_date("2026-08-01").unwrap();
    let time = now() - chrono::Duration::days(age);
    let id = new_run_id();
    let context = RunContext::new(id.clone(), time, date, "f".repeat(64)).unwrap();
    app.store
        .create(&context, "preview", &id, reason, time)
        .unwrap();
    let snapshot = app.snapshots.put(&id, "input", &payload).unwrap();
    app.store
        .prepare(&id, &snapshot, &snapshot.sha256, &[], time)
        .unwrap();
    app.store.finish_preview(&id,&json!({"schema_version":3,"date":date.to_string(),"window_start_utc":context.window_start_utc.to_rfc3339(),"quality":"complete","sources":[]}),"候选",time).unwrap();
    (id, app.snapshots.root.join(snapshot.path))
}
#[test]
fn cleanup_keeps_unknown_modified_unfinished_and_cross_generation_inputs() {
    let (_dir, app) = fixture();
    let (known, path) = preview(&app, 60, None, json!({"old":true}));
    let (_, unknown) = preview(&app, 60, None, json!({"unknown_neighbor":true}));
    fs::write(unknown.parent().unwrap().join("user-notes.txt"), "用户笔记").unwrap();
    let (_, modified) = preview(&app, 60, None, json!({"modified":true}));
    fs::write(&modified, "人工修改").unwrap();
    let (_, coverage) = preview(
        &app,
        60,
        Some("coverage_candidate:job"),
        json!({"coverage":true}),
    );
    let (parent, parent_file) = preview(&app, 60, None, json!({"frozen_parent":true}));
    preview(
        &app,
        1,
        None,
        json!({"recovery_inputs":{"prior_calls":[{"run_id":parent}]}}),
    );
    // The public entry point can still be passed as a function taking a borrowed App.
    let cleanup: fn(&App, DateTime<Utc>, bool) -> Result<_, _> = retention::cleanup;
    let dry = cleanup(&app, now(), false).unwrap();
    assert_eq!(dry.planned_files, 1);
    assert!(path.exists());
    let done = retention::cleanup(&app, now(), true).unwrap();
    assert_eq!(done.deleted_files, 1);
    assert_eq!(done.deleted_runs, 1);
    assert!(!path.exists());
    assert_eq!(app.store.get(&known).unwrap_err().code, "RUN_NOT_FOUND");
    for path in [unknown, modified, coverage, parent_file] {
        assert!(path.exists());
    }
    assert_eq!(
        retention::cleanup(&app, now(), true).unwrap().deleted_files,
        0
    );
}
#[test]
fn current_report_survives_snapshot_expiration_and_maintenance_record_is_idempotent() {
    let (_dir, app) = fixture();
    let (id, path) = preview(&app, 20, None, json!({"expired":true}));
    app.store
        .connection()
        .unwrap()
        .execute(
            "INSERT INTO report_metadata(key,value) VALUES('current_period:weekly:2026-W31',?)",
            [&id],
        )
        .unwrap();
    let done = retention::cleanup(&app, now(), true).unwrap();
    assert_eq!(done.deleted_files, 1);
    assert!(!path.exists());
    assert!(app.store.get(&id).unwrap().snapshot_path.is_none());
    let body = app.store.get(&id).unwrap().markdown.unwrap();
    assert_eq!(body, "候选");
    assert_eq!(
        retention::cleanup(&app, now() + chrono::Duration::days(30), true)
            .unwrap()
            .deleted_runs,
        0
    );
    assert!(!canonical_json(&json!({"body":body})).unwrap().is_empty());
}

#[test]
fn unfinished_backfill_keeps_call_evidence_without_quota_metadata() {
    let (_dir, app) = fixture();
    let (id, path) = preview(&app, 60, Some("backfill:job"), json!({"job":"job"}));
    let conn = app.store.connection().unwrap();
    conn.execute(
        "INSERT INTO report_metadata(key,value) VALUES('backfill_state:job','{}')",
        [],
    )
    .unwrap();
    conn.execute("INSERT INTO report_model_calls(run_id,generation_id,request_fingerprint,logical_step,attempt,call_date,status,usage_json,started_at) VALUES(?,?,'request','batch_000',1,'2026-08-01','succeeded','{\"job_id\":\"job\"}','2026-08-01T00:00:00Z')",rusqlite::params![id,id]).unwrap();
    assert_eq!(
        retention::cleanup(&app, now(), true).unwrap().deleted_files,
        0
    );
    assert!(path.is_file());
    assert_eq!(app.store.calls(&id).unwrap().len(), 1);
    conn.execute(
        "INSERT INTO report_metadata(key,value) VALUES('backfill_complete:job','{}')",
        [],
    )
    .unwrap();
    assert_eq!(
        retention::cleanup(&app, now(), true).unwrap().deleted_files,
        1
    );
    assert!(!path.exists());
}

#[test]
fn cross_generation_protection_ends_only_after_the_owner_is_removed() {
    let (_dir, app) = fixture();
    let (reused, first) = preview(&app, 60, None, json!({}));
    let (prior, second) = preview(&app, 60, None, json!({}));
    let (recovery, third) = preview(&app, 60, None, json!({}));
    let (sibling, fourth) = preview(&app, 60, None, json!({}));
    let (unrelated, other) = preview(&app, 60, None, json!({}));
    let (_, owner) = preview(
        &app,
        60,
        None,
        json!({
            "recovery_inputs": [{"nested":[{"run_id":recovery}]}],
            "reused_calls": {"history":[{"run_id":reused}]},
            "prior_calls": [{"run_id":prior},{"run_id":prior}],
            "unrelated": {"run_id":unrelated}
        }),
    );
    app.store
        .connection()
        .unwrap()
        .execute(
            "UPDATE report_runs SET generation_id=? WHERE run_id=?",
            [&reused, &sibling],
        )
        .unwrap();
    let paths = [first, second, third, fourth];
    let dry = retention::cleanup(&app, now(), false).unwrap();
    assert_eq!((dry.planned_files, dry.preserved_runs), (2, 4));
    assert!(owner.exists() && other.exists());
    let done = retention::cleanup(&app, now(), true).unwrap();
    assert_eq!((done.deleted_files, done.deleted_runs), (2, 2));
    assert!(!owner.exists() && !other.exists());
    assert!(paths.iter().all(|path| path.is_file()));
    let done = retention::cleanup(&app, now(), true).unwrap();
    assert_eq!((done.deleted_files, done.deleted_runs), (4, 4));
    assert!(paths.iter().all(|path| !path.exists()));
}

#[test]
fn unreadable_snapshot_protects_its_generation_without_freezing_unrelated_runs() {
    let (_dir, app) = fixture();
    let (id, path) = preview(&app, 60, None, json!({}));
    let (sibling, related) = preview(&app, 60, None, json!({}));
    let (_, unrelated) = preview(&app, 60, None, json!({}));
    app.store
        .connection()
        .unwrap()
        .execute(
            "UPDATE report_runs SET generation_id=? WHERE run_id=?",
            [&id, &sibling],
        )
        .unwrap();
    fs::remove_file(&path).unwrap();
    let done = retention::cleanup(&app, now(), true).unwrap();
    assert_eq!(
        (done.deleted_files, done.deleted_runs, done.preserved_runs),
        (1, 1, 2)
    );
    assert!(app.store.get(&id).unwrap().snapshot_path.is_some());
    assert!(related.exists() && !unrelated.exists());
}

#[test]
fn absent_snapshot_columns_and_unreadable_complete_references_remain_distinct() {
    let (_dir, app) = fixture();
    let (id, path) = preview(&app, 60, None, json!({"old":true}));
    let conn = app.store.connection().unwrap();
    for (name, hash, protected) in [
        (None, None, false),
        (Some("missing"), None, false),
        (None, Some("unknown"), false),
        (Some(""), Some(""), true),
        (Some("missing"), Some("unknown"), true),
    ] {
        conn.execute(
            "UPDATE report_runs SET snapshot_path=?,snapshot_sha256=? WHERE run_id=?",
            rusqlite::params![name, hash, id],
        )
        .unwrap();
        let result = retention::cleanup(&app, now(), false).unwrap();
        assert_eq!(result.preserved_runs, usize::from(protected));
        assert_eq!(result.planned_files, usize::from(!protected));
        assert!(path.exists());
    }
}

#[test]
fn expired_preview_retention_distinguishes_running_resumable_and_superseded() {
    let (_dir, app) = fixture();
    let conn = app.store.connection().unwrap();
    let mut cases = Vec::new();
    for (status, phase, error, preserve) in [
        ("failed", "prepared", None, true),
        ("cancelled", "generating", Some("MODEL_TIMEOUT"), true),
        ("failed", "db_committed", None, true),
        ("succeeded", "db_committed", None, false),
        ("cancelled", "prepared", Some("RUN_SUPERSEDED"), false),
        ("running", "scanning", Some("RUN_SUPERSEDED"), true),
        ("failed", "scanning", None, false),
        ("failed", "published", None, false),
    ] {
        let (id, path) = preview(&app, 60, Some("coverage_publish:job"), json!({}));
        // Existing finished_at ensures that only the protection rule distinguishes these rows.
        conn.execute(
            "UPDATE report_runs SET status=?,phase=?,error_code=? WHERE run_id=?",
            rusqlite::params![status, phase, error, id],
        )
        .unwrap();
        cases.push((status, phase, path, preserve));
    }
    let done = retention::cleanup(&app, now(), true).unwrap();
    assert_eq!((done.deleted_files, done.preserved_runs), (4, 4));
    for (status, phase, path, preserve) in cases {
        assert_eq!(path.is_file(), preserve, "{status} {phase}");
    }
}

#[test]
fn historical_job_revisions_and_open_budgets_retain_distinct_call_sets() {
    let (_dir, app) = fixture();
    let conn = app.store.connection().unwrap();
    let mut calls = Vec::new();
    for call in 1..=5 {
        let (id, path) = preview(&app, 60, None, json!({}));
        conn.execute(
            "INSERT INTO report_model_calls(call_id,run_id,generation_id,request_fingerprint,
             logical_step,attempt,call_date,status,usage_json,started_at)
             VALUES(?1,?2,?2,'request','batch_000',1,'2026-08-01','succeeded','{}','2026-08-01T00:00:00Z')",
            rusqlite::params![call,id],
        ).unwrap();
        calls.push((id, path));
    }
    for (key, value) in [
        (
            "job_budget_revision:a",
            json!({"revision":{"retained_call_ids":[1]}}),
        ),
        (
            "job_calls_revision:b",
            json!({"revision":{"retained_call_ids":[2,2,"3"]}}),
        ),
        ("backfill_budget:c", json!({"baseline_call_id":3})),
        ("backfill_budget:d", json!({"baseline_call_id":4})),
    ] {
        conn.execute(
            "INSERT INTO report_metadata(key,value) VALUES(?,?)",
            rusqlite::params![key, value.to_string()],
        )
        .unwrap();
    }
    for (completed, kept) in [
        (None, [true, true, false, true, true]),
        (Some("c"), [true, true, false, false, true]),
        (Some("d"), [true, true, false, false, false]),
    ] {
        if let Some(job) = completed {
            conn.execute(
                "INSERT INTO report_metadata(key,value) VALUES(?,'{}')",
                [format!("backfill_complete:{job}")],
            )
            .unwrap();
        }
        let cleanup = retention::cleanup(&app, now(), true).unwrap();
        assert_eq!((cleanup.deleted_runs, cleanup.deleted_files), (1, 1));
        for ((id, path), keep) in calls.iter().zip(kept) {
            assert_eq!(path.is_file(), keep, "{completed:?} {id}");
            assert_eq!(app.store.calls(id).unwrap().len(), usize::from(keep));
        }
    }
}

#[test]
fn invalid_open_job_metadata_stops_before_file_or_ledger_changes() {
    let (_dir, app) = fixture();
    let conn = app.store.connection().unwrap();
    let (id, path) = preview(&app, 60, None, json!({"retained":true}));
    let bytes = fs::read(&path).unwrap();
    let run = app.store.get(&id).unwrap();
    for (value, code) in [("{}", "RETENTION_BUDGET_INVALID"), ("{", "JSON_INVALID")] {
        conn.execute(
            "INSERT OR REPLACE INTO report_metadata(key,value) VALUES('backfill_budget:bad',?)",
            [value],
        )
        .unwrap();
        for execute in [false, true] {
            assert_eq!(
                retention::cleanup(&app, now(), execute).unwrap_err().code,
                code
            );
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert_eq!(app.store.get(&id).unwrap(), run);
        }
    }
    conn.execute(
        "INSERT INTO report_metadata(key,value) VALUES('backfill_complete:bad','{}')",
        [],
    )
    .unwrap();
    assert_eq!(
        retention::cleanup(&app, now(), true).unwrap().deleted_runs,
        1
    );
    assert!(!path.exists());
}
