//! Personal run accounting and bounded diagnostic retention.
use super::core::{
    finish_optional_write, metadata, timestamp, RunRecord, RunStatus, Store,
    PERSONAL_COMPACTED_PREFIX, PERSONAL_RUN_MARKER, PERSONAL_RUN_PREFIX,
};
use super::queries::{
    checked_summary, clear_snapshot_refs, delete_run_preserving_check, has_current_publication,
    parse_personal_calls_used, parse_utc, personal_calls_key, personal_run_key,
    personal_summary_key, prepare_compaction, retention_runs, COMPACTION_BATCH,
};
use crate::{
    infra::sqlite::commit_or_defer_busy, processing_cache::RETENTION_DAYS, types::RunPhase,
    ReportError,
};
use chrono::{DateTime, Utc};
use rusqlite::{params, params_from_iter, Connection, Transaction, TransactionBehavior};
use serde_json::{json, Value};
use std::{
    path::Path,
    time::{Duration, Instant},
};

impl Store {
    /// Called with the report lock held. Final report bytes and call counts are
    /// permanent; personal processing references and repeat-run detail are bounded.
    pub fn compact_personal(&self, now: DateTime<Utc>, root: &Path) -> Result<(), ReportError> {
        self.compact_diagnostics(now, root, Instant::now() + Duration::from_secs(2), false)
    }

    pub fn compact_personal_until(
        &self,
        now: DateTime<Utc>,
        root: &Path,
        deadline: Instant,
    ) -> Result<(), ReportError> {
        self.compact_diagnostics(now, root, deadline, true)
    }

    fn compact_diagnostics(
        &self,
        now: DateTime<Utc>,
        root: &Path,
        deadline: Instant,
        defer_busy: bool,
    ) -> Result<(), ReportError> {
        if Instant::now() >= deadline {
            return Ok(());
        }
        let mut conn = self.connection()?;
        conn.busy_timeout(
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(2)),
        )?;
        let version = data_version(&conn)?;
        prepare_compaction(&conn)?;
        let mut detail_bytes = measure_personal_detail_bytes(&conn, None)?;
        let detail_cutoff = (now - chrono::Duration::days(30)).to_rfc3339();
        let input_cutoff = (now - chrono::Duration::days(RETENTION_DAYS)).to_rfc3339();
        let mut cursor = (String::new(), String::new());
        while Instant::now() < deadline {
            let batch = retention_runs(&conn, Some(&cursor))?;
            if let Some(last) = batch.last() {
                cursor.0.clone_from(&last.created_at);
                cursor.1.clone_from(&last.run_id);
            }
            let done = batch.len() < COMPACTION_BATCH;
            for mut run in batch {
                if Instant::now() >= deadline {
                    return Ok(());
                }
                // 只有明确缺失才允许释放引用，访问失败时仍可能有可恢复的材料和响应。
                let snapshot_exists = match &run.snapshot_path {
                    Some(path) => crate::snapshots::snapshot_exists(&root.join(path))?,
                    None => false,
                };
                let expired = (run.snapshot_path.is_some() && !snapshot_exists)
                    || timestamp_before(&run.created_at, &input_cutoff);
                let compact = detail_bytes > 8 * 1024 * 1024
                    || timestamp_before(&run.created_at, &detail_cutoff);
                if !expired && !compact {
                    continue;
                }
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                if data_version(&tx)? != version || Instant::now() >= deadline {
                    tx.rollback()?;
                    return Ok(());
                }
                let mut changed = expired && expire_snapshot_refs(&tx, &mut run, now)?;
                if compact
                    && !matches!(run.status, RunStatus::Running)
                    && run.phase != RunPhase::DbCommitted
                    && !is_resumable_unpublished_run(&tx, &run, snapshot_exists && !expired)?
                {
                    detail_bytes = detail_bytes.saturating_sub(compact_run_details(&tx, &run)?);
                    changed = true;
                }
                if !changed || !defer_busy {
                    finish_optional_write(tx, changed)?;
                } else if !commit_or_defer_busy(tx)? {
                    return Ok(());
                }
            }
            if done {
                break;
            }
        }
        Ok(())
    }

    pub fn register_personal_run(&self, id: &str) -> Result<(), ReportError> {
        self.get(id)?;
        self.connection()?.execute(
            "INSERT OR IGNORE INTO report_metadata(key,value) VALUES(?,?)",
            params![personal_run_key(id), PERSONAL_RUN_MARKER],
        )?;
        Ok(())
    }

    pub fn is_personal_run(&self, id: &str) -> Result<bool, ReportError> {
        is_personal_run(&self.connection()?, id)
    }

    pub fn personal_calls(&self, scope: &str, date: &str) -> Result<u64, ReportError> {
        used(&self.connection()?, &personal_calls_key(scope, date))
    }
}

fn is_personal_run(conn: &Connection, id: &str) -> Result<bool, ReportError> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM report_metadata WHERE key=? AND value=?)",
        params![personal_run_key(id), PERSONAL_RUN_MARKER],
        |row| row.get(0),
    )?)
}

fn data_version(conn: &Connection) -> Result<i64, ReportError> {
    Ok(conn.query_row("PRAGMA main.data_version", [], |row| row.get(0))?)
}

fn measure_personal_detail_bytes(
    conn: &Connection,
    run_id: Option<&str>,
) -> Result<i64, ReportError> {
    let selected = match run_id {
        Some(_) => "SELECT ?1".to_owned(),
        None => format!(
            "SELECT substr(key,length('{PERSONAL_RUN_PREFIX}')+1) FROM report_metadata
                         WHERE key GLOB '{PERSONAL_RUN_PREFIX}*' AND value='{PERSONAL_RUN_MARKER}'"
        ),
    };
    let sql = format!(
        "WITH selected(run_id) AS ({selected}) SELECT
         (SELECT COALESCE(sum(COALESCE(octet_length(usage_json),0)+1024),0) FROM report_model_calls WHERE run_id IN selected) +
         (SELECT COALESCE(sum(octet_length(metadata_json)),0) FROM report_run_sources WHERE run_id IN selected) +
         (SELECT COALESCE(sum(COALESCE(octet_length(report_json),0)+COALESCE(octet_length(markdown),0)+2048),0)
          FROM report_runs WHERE run_id IN selected AND run_id NOT IN temp.compaction_current)"
    );
    Ok(conn.query_row(&sql, params_from_iter(run_id), |row| row.get(0))?)
}

fn timestamp_before(left: &str, right: &str) -> bool {
    match (parse_utc(left), parse_utc(right)) {
        (Some(left), Some(right)) => left < right,
        _ => left < right, // Keep the historical ordering for malformed timestamps.
    }
}

fn expire_snapshot_refs(
    tx: &Transaction<'_>,
    run: &mut RunRecord,
    now: DateTime<Utc>,
) -> Result<bool, ReportError> {
    let mut changed = clear_snapshot_refs(tx, &run.run_id)?;
    if matches!(run.status, RunStatus::Running)
        && !matches!(
            run.phase,
            RunPhase::Published | RunPhase::Preview | RunPhase::DbCommitted
        )
    {
        run.status = RunStatus::Failed;
        run.error_code = Some("PERSONAL_INPUT_EXPIRED".into());
        run.finished_at = Some(timestamp(now));
        tx.execute(
            "UPDATE report_runs SET status='failed',error_code=?,finished_at=? WHERE run_id=?",
            params![run.error_code, run.finished_at, run.run_id],
        )?;
        changed = true;
    }
    Ok(changed)
}

fn is_resumable_unpublished_run(
    conn: &Connection,
    run: &RunRecord,
    usable_snapshot: bool,
) -> Result<bool, ReportError> {
    Ok(run.run_kind == "report"
        && matches!(run.phase, RunPhase::Prepared | RunPhase::Generating)
        && run.error_code.as_deref() != Some("RUN_SUPERSEDED")
        && usable_snapshot
        && !has_current_publication(conn, &run.scope_id, &run.target_date)?)
}

fn compact_run_details(tx: &Transaction<'_>, run: &RunRecord) -> Result<i64, ReportError> {
    let id = &run.run_id;
    let current: bool = tx.query_row("SELECT ? IN temp.compaction_current", [id], |row| {
        row.get(0)
    })?;
    let compacted_key = format!("{PERSONAL_COMPACTED_PREFIX}{id}");
    let compacted: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM report_metadata WHERE key=?)",
        [&compacted_key],
        |row| row.get(0),
    )?;
    update_personal_summary(tx, run, current, compacted)?;
    let removed = measure_personal_detail_bytes(tx, Some(id))?;
    tx.execute("DELETE FROM report_model_calls WHERE run_id=?", [id])?;
    tx.execute("DELETE FROM report_run_sources WHERE run_id=?", [id])?;
    if current {
        tx.execute(
            "UPDATE report_runs SET snapshot_path=NULL,snapshot_sha256=NULL WHERE run_id=?",
            [id],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO report_metadata(key,value) VALUES(?,'1')",
            [compacted_key],
        )?;
    } else {
        delete_run_preserving_check(tx, id)?;
        tx.execute(
            "DELETE FROM report_metadata WHERE key IN (?,?)",
            params![personal_run_key(id), compacted_key],
        )?;
    }
    Ok(removed)
}

fn update_personal_summary(
    conn: &Connection,
    run: &RunRecord,
    current: bool,
    compacted: bool,
) -> Result<(), ReportError> {
    let id = &run.run_id;
    let key = personal_summary_key(&run.scope_id, &run.target_date);
    let calls = used(conn, &personal_calls_key(&run.scope_id, &run.target_date))?;
    let mut summary = checked_summary(
        metadata(conn, &key)?.as_deref().unwrap_or("{}"),
        &run.target_date,
    )?;
    summary["calls"] = json!(calls.max(summary["calls"].as_u64().unwrap_or(0)));
    let stamp = |text: &str| {
        parse_utc(text)
            .ok_or_else(|| ReportError::new("PERSONAL_RECOVERY_INVALID", "历史运行时间无效"))
    };
    let created = stamp(&run.created_at)?;
    // This is the persisted run lifetime, including time between resumptions.
    let elapsed_ms = run
        .finished_at
        .as_deref()
        .map(stamp)
        .transpose()?
        .and_then(|finished| u64::try_from((finished - created).num_milliseconds()).ok());
    let latest = |at: &Value, previous: &Value| {
        at.as_str().and_then(parse_utc).is_none_or(|time| {
            (created, id.as_str()) >= (time, previous["run_id"].as_str().unwrap_or_default())
        })
    };
    if !compacted {
        let mut add = |key: &str, delta: u64| {
            summary[key] = json!(summary[key].as_u64().unwrap_or(0).saturating_add(delta));
        };
        add("runs", 1);
        add("elapsed_ms_total", elapsed_ms.unwrap_or(0));
        if run.error_code.is_some() {
            add("failures", 1);
            if run.run_kind == "report"
                && run.error_code.as_deref() != Some("RUN_SUPERSEDED")
                && latest(&summary["last_failure_at"], &summary["last_failure"])
            {
                summary["last_failure_at"] = json!(run.created_at);
                summary["last_failure"]["run_id"] = json!(id);
                summary["last_failure"]["error_code"] = json!(run.error_code);
            }
        }
    }
    let save_run = |row: &mut Value| {
        row["run_id"] = json!(id);
        row["quality"] = json!(run.quality);
        row["finished_at"] = json!(run.finished_at);
        row["elapsed_ms"] = json!(elapsed_ms);
    };
    if latest(&summary["last_created_at"], &summary["last_run"]) {
        summary["last_created_at"] = json!(run.created_at);
        save_run(&mut summary["last_run"]);
        summary["last_run"]["status"] = json!(run.status);
    }
    if current {
        save_run(&mut summary["published"]);
    }
    conn.execute("INSERT INTO report_metadata(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key,crate::infra::json::frozen_report_json(&summary)?])?;
    Ok(())
}

fn used(conn: &Connection, key: &str) -> Result<u64, ReportError> {
    parse_personal_calls_used(metadata(conn, key)?.as_deref(), "调用计数记录无效")
}

pub(super) fn record_call(
    conn: &Connection,
    run_id: &str,
    scope: &str,
    target_date: &str,
) -> Result<(), ReportError> {
    if !is_personal_run(conn, run_id)? {
        return Ok(());
    }
    let key = personal_calls_key(scope, target_date);
    let count = used(conn, &key)?;
    conn.execute(
        "INSERT INTO report_metadata(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key, json!({"used":count.saturating_add(1),"last_run_id":run_id}).to_string()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        snapshots::SnapshotStore,
        types::{new_run_id, RunContext, DEFAULT_SCOPE_ID},
    };

    fn historical_run(store: &Store, now: DateTime<Utc>, created_at: &str) -> String {
        let id = new_run_id();
        let created = parse_utc(created_at).unwrap();
        let context =
            RunContext::new(id.clone(), created, now.date_naive(), String::new()).unwrap();
        store
            .create_personal(&context, "report", &id, None, created)
            .unwrap();
        store
            .connection()
            .unwrap()
            .execute(
                "UPDATE report_runs SET created_at=? WHERE run_id=?",
                params![created_at, id],
            )
            .unwrap();
        id
    }

    #[test]
    fn lifecycle_invalid_counters_and_orphan_timestamps_preserve_every_detail() {
        let dir = tempfile::tempdir().unwrap();
        let now = parse_utc("2026-12-01T00:00:00Z").unwrap();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let id = historical_run(&store, now, "2026-10-01T00:00:00Z");
        let conn = store.connection().unwrap();
        conn.execute("UPDATE report_runs SET run_kind='preview',status='succeeded',phase='preview',snapshot_path='missing',snapshot_sha256='x'", []).unwrap();
        conn.execute(
            "INSERT INTO report_run_sources VALUES(?,'source','{}')",
            [&id],
        )
        .unwrap();
        let key = personal_summary_key(DEFAULT_SCOPE_ID, "2026-12-01");
        for bad in [
            json!({"failures":"bad"}),
            json!({"calls":false}),
            json!({"last_failure_at":"z"}),
            json!({"last_failure_at":"2026-11-01T01:00:00Z"}),
            json!({"last_created_at":"invalid"}),
            json!({"last_failure":{"run_id":24}}),
            json!({"last_run":{"run_id":"x","elapsed_ms":-1}}),
            json!({"target_date":"2026-11-30"}),
            json!({"published":[]}),
        ] {
            conn.execute(
                "INSERT OR REPLACE INTO report_metadata VALUES(?,?)",
                params![key, bad.to_string()],
            )
            .unwrap();
            assert!(
                store
                    .compact_personal_until(
                        now,
                        dir.path(),
                        Instant::now() + Duration::from_secs(2)
                    )
                    .is_err(),
                "{bad}"
            );
            assert_eq!(
                store.get(&id).unwrap().snapshot_path.as_deref(),
                Some("missing")
            );
            assert_eq!(metadata(&conn, &key).unwrap().unwrap(), bad.to_string());
            assert_eq!(
                conn.query_row("SELECT count(*) FROM report_run_sources", [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                1
            );
        }
    }

    #[test]
    fn lifecycle_alert_order_survives_compaction_and_legacy_fields_round_trip() {
        for (first, second, winner) in [
            ("2026-10-01T09:00:00+08:00", "2026-10-01T02:00:00Z", "a"),
            ("2026-10-01T09:00:00+08:00", "2026-10-01T01:00:00Z", "f"),
            ("2026-10-01T01:00:00Z", "2026-10-01T01:00:00Z", "f"),
            ("2026-10-01T01:00:00Z", "2026-10-01T01:00:00.000001Z", "a"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let now = parse_utc("2026-12-01T00:00:00Z").unwrap();
            let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
            let conn = store.connection().unwrap();
            let key = personal_summary_key(DEFAULT_SCOPE_ID, "2026-12-01");
            let retained = r#"{"target_date":"2026-12-01","extension":[1,"old"],"exact":1234567890123456789012345,"runs":9,"last_run":{"run_id":"old","extra":7},"last_failure":{"run_id":"old","audit":true}}"#;
            conn.execute(
                "INSERT INTO report_metadata VALUES(?,?)",
                params![key, retained],
            )
            .unwrap();
            for (name, at) in [("f", first), ("a", second)] {
                let id = name.repeat(32);
                let context = RunContext::new(
                    id.clone(),
                    parse_utc(at).unwrap(),
                    now.date_naive(),
                    String::new(),
                )
                .unwrap();
                store
                    .create_personal(&context, "report", &id, None, now)
                    .unwrap();
                store.fail(&id, "MODEL_TIMEOUT", false, now).unwrap();
                conn.execute(
                    "UPDATE report_runs SET created_at=? WHERE run_id=?",
                    params![at, id],
                )
                .unwrap();
            }
            let check = || {
                let issues =
                    crate::personal_recovery::issues(&conn, DEFAULT_SCOPE_ID, now).unwrap();
                assert_eq!(issues.len(), 1);
                assert_eq!(issues[0].run_id, winner.repeat(32), "{first} {second}");
            };
            check();
            store.compact_personal(now, dir.path()).unwrap();
            check();
            let text = metadata(&conn, &key).unwrap().unwrap();
            assert!(text.contains("1234567890123456789012345"));
            let saved: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(saved["runs"], 11);
            assert_eq!(saved["last_run"]["run_id"], winner.repeat(32));
            assert_eq!(saved["extension"], json!([1, "old"]));
            assert_eq!(saved["last_run"]["extra"], 7);
            assert_eq!(saved["last_failure"]["audit"], true);
        }
    }

    #[test]
    fn lifecycle_legacy_publication_without_daily_row_keeps_its_latest_body_and_alert() {
        use crate::store::queries::published_daily_report;
        let dir = tempfile::tempdir().unwrap();
        let now = parse_utc("2026-12-01T00:00:00Z").unwrap();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let conn = store.connection().unwrap();
        let old = historical_run(&store, now, "2026-10-01T09:00:00+08:00");
        let latest = historical_run(&store, now, "2026-10-01T02:00:00Z");
        conn.execute(
            "UPDATE report_runs SET phase='published',status='succeeded',report_json='invalid'",
            [],
        )
        .unwrap();
        let body = r#"{"schema_version":6,"items":[],"quality":"partial","gaps":[{"code":"MODEL_TIMEOUT"}]}"#;
        conn.execute(
            "UPDATE report_runs SET report_json=? WHERE run_id=?",
            params![body, latest],
        )
        .unwrap();
        let check = || {
            let selected = published_daily_report(&conn, now.date_naive())
                .unwrap()
                .unwrap();
            assert_eq!(selected.run_id, latest);
            assert_eq!(selected.report_json.as_deref(), Some(body));
            let issues = crate::personal_recovery::issues(&conn, DEFAULT_SCOPE_ID, now).unwrap();
            assert_eq!(issues.len(), 1);
            assert_eq!(issues[0].run_id, latest);
            assert_eq!(issues[0].reason_codes, ["MODEL_TIMEOUT"]);
        };
        check();
        store.compact_personal(now, dir.path()).unwrap();
        check();
        assert!(store.get(&old).is_err());
        assert_eq!(
            conn.query_row("SELECT count(*) FROM daily_reports", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn lifecycle_only_optional_commit_contention_yields_after_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let id = historical_run(&store, now, &timestamp(now - chrono::Duration::days(40)));
        store.fail(&id, "MODEL_TIMEOUT", false, now).unwrap();
        let reader = store.connection().unwrap();
        reader
            .execute(
                "UPDATE report_runs SET snapshot_path='missing',snapshot_sha256='old'",
                [],
            )
            .unwrap();
        reader
            .execute_batch("PRAGMA journal_mode=DELETE; BEGIN; SELECT run_id FROM report_runs")
            .unwrap();
        let until = || Instant::now() + Duration::from_millis(300);
        store
            .compact_personal_until(now, dir.path(), until())
            .unwrap();
        assert_eq!(
            store.get(&id).unwrap().snapshot_path.as_deref(),
            Some("missing")
        );
        let key = personal_summary_key(DEFAULT_SCOPE_ID, &now.date_naive().to_string());
        assert!(metadata(&reader, &key).unwrap().is_none());
        assert_eq!(
            store.compact_personal(now, dir.path()).unwrap_err().code,
            "REPORT_DATABASE_FAILED"
        );
        reader.execute_batch("ROLLBACK").unwrap();
        store
            .compact_personal_until(now, dir.path(), until())
            .unwrap();
        assert!(metadata(&reader, &key).unwrap().is_some());
        assert_eq!(store.get(&id).unwrap_err().code, "RUN_NOT_FOUND");
    }

    #[test]
    fn lifecycle_non_busy_commit_error_is_not_deferred() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys=ON; CREATE TABLE owner(id INTEGER PRIMARY KEY);
            CREATE TABLE entry(id INTEGER REFERENCES owner DEFERRABLE INITIALLY DEFERRED);",
        )
        .unwrap();
        let tx = conn.transaction().unwrap();
        tx.execute("INSERT INTO entry VALUES(7)", []).unwrap();
        assert_eq!(
            ReportError::from(commit_or_defer_busy(tx).unwrap_err()).code,
            "REPORT_DATABASE_FAILED"
        );
        assert!(conn.is_autocommit());
        assert_eq!(
            conn.query_row("SELECT count(*) FROM entry", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn lifecycle_null_usage_costs_one_kib_and_respects_the_exact_limit() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let id = historical_run(&store, now, &timestamp(now));
        store.fail(&id, "MODEL_TIMEOUT", false, now).unwrap();
        let conn = store.connection().unwrap();
        conn.execute("INSERT INTO report_model_calls(run_id,generation_id,request_fingerprint,logical_step,attempt,call_date,status,started_at)
            VALUES(?1,?1,'req','summary',1,'2026-11-01','unknown',?2)",params![id,timestamp(now)]).unwrap();
        let date = now.date_naive().to_string();
        record_call(&conn, &id, DEFAULT_SCOPE_ID, &date).unwrap();
        conn.execute(
            "INSERT INTO report_run_sources VALUES(?,'s',zeroblob(8388608-3072))",
            [&id],
        )
        .unwrap();
        prepare_compaction(&conn).unwrap();
        assert_eq!(measure_personal_detail_bytes(&conn, None).unwrap(), 8388608);
        store.compact_personal(now, dir.path()).unwrap();
        assert_eq!(store.calls(&id).unwrap().len(), 1);
        conn.execute(
            "INSERT INTO report_run_sources VALUES(?,'extra','x')",
            [&id],
        )
        .unwrap();
        store.compact_personal(now, dir.path()).unwrap();
        assert_eq!(store.get(&id).unwrap_err().code, "RUN_NOT_FOUND");
        assert_eq!(store.personal_calls(DEFAULT_SCOPE_ID, &date).unwrap(), 1);
    }

    #[test]
    fn expired_empty_references_do_not_need_a_write_lock() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let old = now - chrono::Duration::days(10);
        let id = historical_run(&store, now, &timestamp(old));
        store.fail(&id, "MODEL_TIMEOUT", false, old).unwrap();
        let reader = store.connection().unwrap();
        reader.execute(
            "INSERT INTO report_model_calls(run_id,generation_id,request_fingerprint,logical_step,
             attempt,call_date,status,started_at) VALUES(?1,?1,'req','summary',1,'2026-11-01','unknown',?2)",
            params![id,timestamp(old)],
        ).unwrap();
        reader
            .execute_batch("BEGIN; SELECT run_id FROM report_runs")
            .unwrap();
        let lock = crate::infra::locking::ReportLock::acquire(
            &store.path,
            DEFAULT_SCOPE_ID,
            Duration::ZERO,
        )
        .unwrap();
        let reopened = Store::open_locked(&store.path, now, &lock).unwrap();
        reopened.recover_interrupted(now, &lock).unwrap();
        store.compact_personal(now, dir.path()).unwrap();
        reader.execute_batch("ROLLBACK").unwrap();
        assert_eq!(
            store.get(&id).unwrap().error_code.as_deref(),
            Some("MODEL_TIMEOUT")
        );
        assert_eq!(store.calls(&id).unwrap()[0]["status"], "unknown");
    }

    #[test]
    fn expired_call_references_are_cleared_even_when_the_run_has_none() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let old = now - chrono::Duration::days(10);
        let id = historical_run(&store, now, &timestamp(old));
        store.fail(&id, "MODEL_TIMEOUT", false, old).unwrap();
        let conn = store.connection().unwrap();
        conn.execute(
            "INSERT INTO report_model_calls(run_id,generation_id,request_fingerprint,logical_step,
             attempt,call_date,status,started_at,request_path,response_sha256)
             VALUES(?1,?1,'req','summary',1,'2026-11-01','unknown',?2,'retired.json','hash')",
            params![id, timestamp(old)],
        )
        .unwrap();
        store.compact_personal(now, dir.path()).unwrap();
        let calls = store.calls(&id).unwrap();
        assert_eq!(calls.len(), 1);
        assert!(calls[0]["request_path"].is_null() && calls[0]["response_sha256"].is_null());
        assert_eq!(calls[0]["status"], "unknown");
    }

    #[test]
    fn unsatisfied_daily_pointer_never_releases_resumable_material_under_pressure() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let id = historical_run(&store, now, &timestamp(now));
        let snapshots = SnapshotStore::new(dir.path().join("inputs"), 1024).unwrap();
        let input = snapshots
            .put(&id, "personal-input", &json!({"version":7}))
            .unwrap();
        store.prepare(&id, &input, &input.sha256, &[], now).unwrap();
        store.fail(&id, "MODEL_TIMEOUT", false, now).unwrap();
        let conn = store.connection().unwrap();
        let day = now.date_naive().to_string();
        conn.execute(
            "INSERT INTO report_run_sources VALUES(?,'s',zeroblob(8388609))",
            [&id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO daily_reports(date,completed_work,work_summary,next_plan,raw_json,current_run_id)
             VALUES(?,'','','','{}',NULL)",
            [&day],
        ).unwrap();
        store.compact_personal(now, &snapshots.root).unwrap();
        assert_eq!(store.pending(Some(&day)).unwrap().len(), 1);
        assert_eq!(
            store.get(&id).unwrap().snapshot_sha256.as_deref(),
            Some(input.sha256.as_str())
        );
        assert_eq!(snapshots.read(&input).unwrap(), json!({"version":7}));
        let issues = crate::personal_recovery::issues(&conn, DEFAULT_SCOPE_ID, now).unwrap();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].reason_codes, ["MODEL_TIMEOUT"]);
    }

    #[test]
    fn inaccessible_snapshot_is_not_an_expired_input() {
        let dir = tempfile::tempdir().unwrap();
        let now = parse_utc("2026-12-01T00:00:00Z").unwrap();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let snapshots = SnapshotStore::new(dir.path().join("inputs"), 1024).unwrap();
        let id = historical_run(&store, now, "2026-11-30T00:00:00Z");
        let snapshot = snapshots.put(&id, "personal-input", &json!({})).unwrap();
        store
            .prepare(&id, &snapshot, &snapshot.sha256, &[], now)
            .unwrap();
        let before = store.get(&id).unwrap();
        let path = snapshots.root.join(&snapshot.path);
        std::fs::rename(&path, dir.path().join("original")).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(store.compact_personal(now, &snapshots.root).is_err());
        assert_eq!(store.get(&id).unwrap(), before);
        assert_ne!(
            snapshots.read(&snapshot).unwrap_err().code,
            "SNAPSHOT_MISSING"
        );
        std::fs::remove_dir(&path).unwrap();
        assert_eq!(
            snapshots.read(&snapshot).unwrap_err().code,
            "SNAPSHOT_MISSING"
        );
        store.compact_personal(now, &snapshots.root).unwrap();
        assert_eq!(
            store.get(&id).unwrap().error_code.as_deref(),
            Some("PERSONAL_INPUT_EXPIRED")
        );
    }

    #[test]
    fn snapshot_expiry_uses_absolute_microsecond_boundary_and_fixed_finish_time() {
        let dir = tempfile::tempdir().unwrap();
        let now = parse_utc("2026-12-01T00:00:00Z").unwrap();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let snapshots = SnapshotStore::new(dir.path().join("inputs"), 1024).unwrap();
        let runs = [
            ("2026-11-24T07:59:59.999999+08:00", true),
            ("2026-11-24T00:00:00.000000+00:00", false),
            ("2026-11-23T19:00:00.000001-05:00", false),
        ]
        .map(|(created, expired)| {
            let id = historical_run(&store, now, created);
            let reference = snapshots.put(&id, "personal-input", &json!({})).unwrap();
            store
                .prepare(
                    &id,
                    &reference,
                    &reference.sha256,
                    &[],
                    parse_utc(created).unwrap(),
                )
                .unwrap();
            (id, expired)
        });
        store.compact_personal(now, &snapshots.root).unwrap();
        for (id, expired) in runs {
            let run = store.get(&id).unwrap();
            assert_eq!(run.snapshot_path.is_none(), expired);
            assert_eq!(
                run.error_code.as_deref(),
                expired.then_some("PERSONAL_INPUT_EXPIRED")
            );
            assert_eq!(
                run.finished_at.as_deref(),
                expired.then_some("2026-12-01T00:00:00.000000+00:00")
            );
        }
    }

    #[test]
    fn compaction_protects_a_resumable_failure_at_the_absolute_input_cutoff() {
        let dir = tempfile::tempdir().unwrap();
        let now = parse_utc("2026-12-01T00:00:00Z").unwrap();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let snapshots = SnapshotStore::new(dir.path().join("inputs"), 1024).unwrap();
        let id = historical_run(&store, now, "2026-11-23T19:00:00.000000-05:00");
        let snapshot = snapshots.put(&id, "personal-input", &json!({})).unwrap();
        let source = json!({"source_id": "S001", "note": "x".repeat(8 * 1024 * 1024)});
        store
            .prepare(&id, &snapshot, &snapshot.sha256, &[source], now)
            .unwrap();
        store.fail(&id, "MODEL_TIMEOUT", false, now).unwrap();

        store.compact_personal(now, &snapshots.root).unwrap();
        let protected = store.get(&id).unwrap();
        assert_eq!(
            protected.snapshot_path.as_deref(),
            Some(snapshot.path.as_str())
        );
        assert_eq!(protected.error_code.as_deref(), Some("MODEL_TIMEOUT"));

        store
            .compact_personal(now + chrono::Duration::microseconds(1), &snapshots.root)
            .unwrap();
        assert_eq!(store.get(&id).unwrap_err().code, "RUN_NOT_FOUND");
    }

    #[test]
    fn malformed_report_fields_stop_retention_before_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let now = parse_utc("2026-12-01T00:00:00Z").unwrap();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let id = historical_run(&store, now, "2026-10-30T23:59:59Z");
        store.fail(&id, "MODEL_TIMEOUT", false, now).unwrap();
        let conn = store.connection().unwrap();
        for field in [
            "report_json",
            "markdown",
            "context_json",
            "updated_at",
            "previous_sha256",
        ] {
            for value in ["X'41'", "CAST(X'ff' AS TEXT)"] {
                conn.execute_batch(&format!("UPDATE report_runs SET {field}={value}"))
                    .unwrap();
                assert!(retention_runs(&conn, None).is_err(), "{field}={value}");
                assert!(store.compact_personal(now, dir.path()).is_err());
                assert_eq!(
                    conn.query_row("SELECT run_id FROM report_runs", [], |row| row
                        .get::<_, String>(0))
                        .unwrap(),
                    id
                );
            }
            conn.execute_batch(&format!("UPDATE report_runs SET {field}='ok'"))
                .unwrap();
        }
        let projected = retention_runs(&conn, None).unwrap();
        assert_eq!(projected.len(), 1);
        assert!(projected[0].markdown.is_none() && projected[0].report_json.is_none());
        assert_eq!(store.get(&id).unwrap().markdown.as_deref(), Some("ok"));
        store.compact_personal(now, dir.path()).unwrap();
        assert!(store.get(&id).is_err());
    }

    #[test]
    fn compaction_index_is_local_and_detects_a_publication_from_another_connection() {
        let dir = tempfile::tempdir().unwrap();
        let now = parse_utc("2026-12-01T00:00:00Z").unwrap();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let id = historical_run(&store, now, "2026-10-31T23:59:59Z");
        let mut first = store.connection().unwrap();
        let version = data_version(&first).unwrap();
        prepare_compaction(&first).unwrap();
        let indexed = |conn: &Connection| {
            conn.query_row("SELECT ? IN temp.compaction_current", [&id], |row| {
                row.get::<_, bool>(0)
            })
        };
        assert!(!indexed(&first).unwrap());
        first
            .execute(
                "UPDATE report_runs SET status='succeeded',phase='published' WHERE run_id=?",
                [&id],
            )
            .unwrap();
        assert_eq!(data_version(&first).unwrap(), version);
        let other = store.connection().unwrap();
        assert!(indexed(&other).is_err());
        other.execute("INSERT INTO daily_reports(date,completed_work,work_summary,next_plan,raw_json,current_run_id) VALUES(?,'','','','{}',?)",
            params![now.date_naive().to_string(),id]).unwrap();
        let tx = first
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        assert_ne!(data_version(&tx).unwrap(), version);
        tx.rollback().unwrap();
        store.compact_personal(now, dir.path()).unwrap();
        assert_eq!(store.get(&id).unwrap().run_id, id);
        assert!(
            metadata(&other, &format!("{PERSONAL_COMPACTED_PREFIX}{id}"))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn corrupted_summary_cannot_erase_details_or_wrap_lifetime_counters() {
        let dir = tempfile::tempdir().unwrap();
        let now = parse_utc("2026-12-01T00:00:00Z").unwrap();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let id = historical_run(&store, now, "2026-10-31T23:59:59Z");
        store.fail(&id, "MODEL_TIMEOUT", false, now).unwrap();
        let key = personal_summary_key(DEFAULT_SCOPE_ID, &now.date_naive().to_string());
        let conn = store.connection().unwrap();
        let save = |raw: &str| {
            conn.execute(
                "INSERT OR REPLACE INTO report_metadata(key,value) VALUES(?,?)",
                params![key, raw],
            )
            .unwrap();
        };
        for malformed in [
            "[]",
            "false",
            "null",
            r#"{"runs":"1"}"#,
            r#"{"failures":-1}"#,
            r#"{"elapsed_ms_total":null}"#,
        ] {
            save(malformed);
            assert!(store.compact_personal(now, dir.path()).is_err());
            assert_eq!(metadata(&conn, &key).unwrap().as_deref(), Some(malformed));
            assert_eq!(
                store.get(&id).unwrap().error_code.as_deref(),
                Some("MODEL_TIMEOUT")
            );
        }
        save(&json!({"runs":u64::MAX,"failures":u64::MAX,"elapsed_ms_total":u64::MAX,"retained":"ok"}).to_string());
        store.compact_personal(now, dir.path()).unwrap();
        let summary: Value =
            serde_json::from_str(&metadata(&conn, &key).unwrap().unwrap()).unwrap();
        for field in ["runs", "failures", "elapsed_ms_total"] {
            assert_eq!(summary[field], u64::MAX);
        }
        assert_eq!(summary["retained"], "ok");
        assert_eq!(summary["last_failure"]["run_id"], id);
        assert_eq!(store.get(&id).unwrap_err().code, "RUN_NOT_FOUND");
    }

    #[test]
    fn detail_expiry_and_latest_failure_compare_instants_across_encodings() {
        let dir = tempfile::tempdir().unwrap();
        let now = parse_utc("2026-12-01T00:00:00Z").unwrap();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let older = historical_run(&store, now, "2026-10-31T23:59:59Z");
        let newer = historical_run(&store, now, "2026-10-31T23:59:59.000001+00:00");
        let boundary = historical_run(&store, now, "2026-10-31T20:00:00.000000-04:00");
        for id in [&older, &newer, &boundary] {
            store.fail(id, "MODEL_TIMEOUT", false, now).unwrap();
        }
        store.compact_personal(now, dir.path()).unwrap();
        assert!(store.get(&boundary).is_ok());
        let summary = metadata(
            &store.connection().unwrap(),
            &personal_summary_key(DEFAULT_SCOPE_ID, &now.date_naive().to_string()),
        )
        .unwrap()
        .unwrap();
        let summary: Value = serde_json::from_str(&summary).unwrap();
        assert_eq!(summary["runs"], 2);
        assert_eq!(summary["last_failure"]["run_id"], newer);
        assert_eq!(summary["last_run"]["run_id"], newer);
    }

    #[test]
    fn detail_lengths_match_persisted_bytes_including_nulls_and_embedded_nuls() {
        for encoding in ["UTF-8", "UTF-16le", "UTF-16be"] {
            let conn = Connection::open_in_memory().unwrap();
            conn.pragma_update(None, "encoding", encoding).unwrap();
            conn.execute_batch("CREATE TABLE sample(payload TEXT)")
                .unwrap();
            for value in [Some(""), Some("成本\0📝"), None] {
                conn.execute("INSERT INTO sample VALUES(?)", [value])
                    .unwrap();
                let sizes: (Option<i64>,Option<i64>)=conn.query_row(
                    "SELECT octet_length(payload),length(CAST(payload AS BLOB)) FROM sample WHERE rowid=last_insert_rowid()",
                    [],
                    |row| row.try_into(),
                ).unwrap();
                assert_eq!(sizes.0, sizes.1, "{encoding}");
            }
        }
    }

    #[test]
    fn compacting_diagnostics_keeps_counts_without_manufacturing_missing_reports() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let past = now - chrono::Duration::days(40);
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let conn = store.connection().unwrap();
        let attempts = [
            ("preview", "MODEL_TIMEOUT"),
            ("model_check", "MODEL_CONNECTION_FAILED"),
            ("report", "RUN_SUPERSEDED"),
            ("report", "MODEL_TIMEOUT"),
            ("preview", "MODEL_CONNECTION_FAILED"),
        ];
        let issue_codes = || {
            crate::personal_recovery::issues(&conn, DEFAULT_SCOPE_ID, now)
                .unwrap()
                .into_iter()
                .flat_map(|issue| issue.reason_codes)
                .collect::<Vec<_>>()
        };
        for (index, (kind, code)) in attempts.into_iter().enumerate() {
            let context = RunContext::new(
                new_run_id(),
                past + chrono::Duration::seconds(index as i64),
                past.date_naive(),
                String::new(),
            )
            .unwrap();
            store
                .create_personal(&context, kind, &context.run_id, None, context.started_at)
                .unwrap();
            store
                .fail(&context.run_id, code, false, context.started_at)
                .unwrap();
            let before = issue_codes();
            store.compact_personal(now, dir.path()).unwrap();
            assert_eq!(issue_codes(), before);
        }
        assert_eq!(issue_codes(), ["MODEL_TIMEOUT"]);
        let key = personal_summary_key(DEFAULT_SCOPE_ID, &past.date_naive().to_string());
        let summary: Value =
            serde_json::from_str(&metadata(&conn, &key).unwrap().unwrap()).unwrap();
        assert_eq!(summary["runs"], 5);
        assert_eq!(summary["failures"], 5);
    }

    #[test]
    fn detail_bytes_count_published_and_unpublished_material_at_the_same_rates() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let [published, other, historical] =
            [(); 3].map(|_| historical_run(&store, now, &timestamp(now)));
        let conn = store.connection().unwrap();
        let usage = r#"{"tokens":1}"#;
        let source = r#"{"name":"文"}"#;
        let body = "正文";
        for id in [&published, &other, &historical] {
            conn.execute(
                "INSERT INTO report_model_calls(run_id,generation_id,request_fingerprint,logical_step,attempt,call_date,status,started_at,usage_json)
                 VALUES(?1,?1,'request','summary',1,'2026-11-01','succeeded',?2,?3)", params![id,timestamp(now),usage],
            ).unwrap();
            conn.execute(
                "INSERT INTO report_run_sources(run_id,source_id,metadata_json) VALUES(?,'S001',?)",
                params![id, source],
            )
            .unwrap();
            conn.execute(
                "UPDATE report_runs SET report_json='{}',markdown=? WHERE run_id=?",
                params![body, id],
            )
            .unwrap();
        }
        conn.execute(
            "UPDATE report_metadata SET value='4' WHERE key=?",
            [personal_run_key(&historical)],
        )
        .unwrap();
        conn.execute("INSERT INTO daily_reports(date,completed_work,work_summary,next_plan,raw_json,current_run_id) VALUES(?,'','','','{}',?)",
            params![now.date_naive().to_string(),published]).unwrap();
        let calls_and_sources = (usage.len() + 1024 + source.len()) as i64;
        let unpublished = calls_and_sources + 2048 + 2 + body.len() as i64;
        prepare_compaction(&conn).unwrap();
        assert_eq!(
            measure_personal_detail_bytes(&conn, Some(&published)).unwrap(),
            calls_and_sources
        );
        assert_eq!(
            measure_personal_detail_bytes(&conn, Some(&other)).unwrap(),
            unpublished
        );
        assert_eq!(
            measure_personal_detail_bytes(&conn, None).unwrap(),
            calls_and_sources + unpublished
        );
    }

    #[test]
    fn pending_reports_and_rollback_distinguish_staged_reports_with_unknown_calls() {
        use crate::store::queries::{
            pending_personal_runs_with_unresolved_calls, run_attention_counts,
        };

        let dir = tempfile::tempdir().unwrap();
        let now = parse_utc("2026-12-01T00:00:00Z").unwrap();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let earlier = now - chrono::Duration::minutes(1);
        let generating = historical_run(&store, now, &timestamp(earlier));
        let [staged, superseded, coverage] =
            [(); 3].map(|_| historical_run(&store, now, &timestamp(now)));
        let conn = store.connection().unwrap();
        for (id, phase, error, reason) in [
            (&generating, "generating", None, None),
            (&staged, "db_committed", None, None),
            (&superseded, "prepared", Some("RUN_SUPERSEDED"), None),
            (&coverage, "prepared", None, Some("coverage_publish:job")),
        ] {
            conn.execute(
                "UPDATE report_runs SET phase=?1,status='failed',error_code=?2,regeneration_reason=?3 WHERE run_id=?4",
                params![phase, error, reason, id],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO report_model_calls(run_id,generation_id,request_fingerprint,logical_step,attempt,call_date,status,started_at)
             SELECT run_id,generation_id,'request','summary',1,target_date,'unknown',created_at FROM report_runs",
            [],
        )
        .unwrap();

        let pending: Vec<_> = store
            .pending(None)
            .unwrap()
            .into_iter()
            .map(|run| run.run_id)
            .collect();
        assert_eq!(pending, [staged, generating.clone()]);
        assert_eq!(run_attention_counts(&conn, now, &[]).unwrap().pending, 2);
        let blocked: Vec<_> = pending_personal_runs_with_unresolved_calls(&conn, DEFAULT_SCOPE_ID)
            .unwrap()
            .into_iter()
            .map(|run| run.run_id)
            .collect();
        assert_eq!(blocked, [generating]);
    }

    #[test]
    fn startup_and_explicit_resume_interrupt_only_their_own_reserved_calls() {
        use crate::infra::locking::ReportLock;
        let dir = tempfile::tempdir().unwrap();
        let now = parse_utc("2026-12-01T00:00:00Z").unwrap();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let lock = ReportLock::acquire(&store.path, DEFAULT_SCOPE_ID, Duration::ZERO).unwrap();
        let [personal, legacy, other] =
            [(); 3].map(|_| historical_run(&store, now, &timestamp(now)));
        let conn = store.connection().unwrap();
        conn.execute("UPDATE report_runs SET phase='generating'", [])
            .unwrap();
        conn.execute(
            "UPDATE report_metadata SET value='4' WHERE key=?",
            [personal_run_key(&legacy)],
        )
        .unwrap();
        conn.execute(
            "DELETE FROM report_metadata WHERE key=?",
            [personal_run_key(&other)],
        )
        .unwrap();
        for status in ["reserved", "succeeded", "failed", "unknown"] {
            conn.execute(
                "INSERT INTO report_model_calls(run_id,generation_id,request_fingerprint,logical_step,attempt,call_date,status,started_at)
                 SELECT run_id,generation_id,'request','summary',1,target_date,?,created_at FROM report_runs",
                [status],
            )
            .unwrap();
        }
        let read_calls = |id: &str| store.calls(id).unwrap();
        let original = read_calls(&personal);
        let preserved = read_calls(&other);
        let historical = read_calls(&legacy);
        store.recover_interrupted(now, &lock).unwrap();
        let calls = read_calls(&personal);
        assert_eq!(calls[0]["status"], "unknown");
        assert_eq!(calls[0]["error_code"], "CALL_RESULT_UNKNOWN");
        assert_eq!(calls[0]["finished_at"], timestamp(now));
        assert_eq!(calls[1..], original[1..]);
        assert_eq!(read_calls(&legacy), historical);
        assert_eq!(read_calls(&other), preserved);
        let later = now + chrono::Duration::seconds(1);
        store.resume(&legacy, later).unwrap();
        store.recover_interrupted(later, &lock).unwrap();
        let resumed = read_calls(&legacy);
        assert_eq!(resumed[0]["status"], "unknown");
        assert_eq!(resumed[0]["error_code"], "CALL_RESULT_UNKNOWN");
        assert_eq!(resumed[0]["finished_at"], timestamp(later));
        assert_eq!(resumed[1..], historical[1..]);
        assert_eq!(read_calls(&personal), calls);
        assert_eq!(read_calls(&other), preserved);
    }

    #[test]
    fn recovery_candidates_require_the_supported_personal_marker() {
        use crate::store::queries::visit_personal_recovery_candidates;
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let id = historical_run(&store, now, &timestamp(now));
        let conn = store.connection().unwrap();
        let candidates = || {
            let mut ids = Vec::new();
            visit_personal_recovery_candidates(&conn, DEFAULT_SCOPE_ID, |row| {
                ids.push(row.run_id);
                Ok(())
            })
            .unwrap();
            ids
        };
        assert_eq!(candidates(), std::slice::from_ref(&id));
        conn.execute(
            "UPDATE report_metadata SET value='4' WHERE key=?",
            [personal_run_key(&id)],
        )
        .unwrap();
        assert!(!store.is_personal_run(&id).unwrap());
        assert!(candidates().is_empty());
    }
}
