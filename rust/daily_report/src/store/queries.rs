use super::core::{
    finish_optional_write, query, query_without_text, snapshot_from_columns, ReportTable,
    RunRecord, Store, CURRENT_PERIOD_PREFIX, PERSONAL_CALLS_PREFIX, PERSONAL_COMPACTED_PREFIX,
    PERSONAL_RUN_MARKER, PERSONAL_RUN_PREFIX, PERSONAL_SUMMARY_PREFIX, SEARCH_REVISION_KEYS,
    SEARCH_REVISION_TRIGGERS,
};
use crate::{infra::json::valid_run_id, snapshots::SnapshotRef, ReportError};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use rusqlite::{
    params, Connection, OptionalExtension, Statement, Transaction, TransactionBehavior,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

// 已提交的正文可以恢复发布，但不能再预约模型调用，也不阻止旧版本回滚。
pub(super) const MODEL_INPUT_PHASES: &str = "phase IN ('prepared','generating')";
pub(super) const RESUMABLE_PHASES: &str = "phase IN ('prepared','generating','db_committed')";
pub(super) const RESUMABLE_STATUS: &str =
    "status!='succeeded' AND COALESCE(error_code,'')!='RUN_SUPERSEDED'";

fn pending_report_predicate(phases: &'static str) -> String {
    // 仅自动列举跳过历史覆盖任务。显式恢复和重新生成仍各自决定类型、冲突与范围。
    format!(
        "run_kind='report' AND {phases} AND {RESUMABLE_STATUS}
             AND COALESCE(regeneration_reason,'') NOT LIKE 'coverage_publish:%'"
    )
}

const VALID_PUBLISHED_SUMMARY_PREDICATE: &str =
    "(COALESCE(json_extract(p.report_json,'$.schema_version'),0) NOT IN (5,6)
      OR json_array_length(p.report_json,'$.items')>0 OR p.quality='no_changes')";
const CURRENT_PUBLICATIONS: &str =
    "SELECT d.date, p.run_id, p.scope_id FROM daily_reports d JOIN report_runs p ON p.run_id=d.current_run_id
     WHERE p.target_date=d.date AND p.run_kind='report' AND p.phase='published' AND p.status='succeeded'";

pub(crate) struct PublishedDailyRow {
    pub run_id: String,
    pub quality: Option<String>,
    pub output_path: Option<String>,
    pub expected_sha256: Option<String>,
    pub report_json: Option<String>,
}

#[derive(Default)]
pub(crate) struct RunAttentionCounts {
    pub pending: usize,
    pub recent_failures: usize,
    pub resolved_failures: usize,
    pub failures: Vec<String>,
}

pub(crate) struct PersonalRecoveryCandidateRow<'row> {
    pub target_date: String,
    pub run_id: String,
    pub created_at: Option<DateTime<Utc>>,
    pub retrying: bool,
    pub published: bool,
    pub report_json: Option<&'row str>,
    pub error_code: Option<String>,
    pub calls_budget_json: Option<String>,
}

pub(crate) struct UnresolvedPersonalRunRow {
    pub run_id: String,
    pub snapshot: Option<SnapshotRef>,
}

pub(crate) fn personal_run_key(run_id: &str) -> String {
    format!("{PERSONAL_RUN_PREFIX}{run_id}")
}

pub(super) fn personal_run_predicate() -> String {
    format!("EXISTS(SELECT 1 FROM report_metadata m WHERE m.key='{PERSONAL_RUN_PREFIX}'||r.run_id AND m.value='{PERSONAL_RUN_MARKER}')")
}

pub(crate) fn parse_personal_calls_used(
    record: Option<&str>,
    invalid_message: &str,
) -> Result<u64, ReportError> {
    let Some(record) = record else {
        return Ok(0);
    };
    serde_json::from_str::<serde_json::Value>(record)?["used"]
        .as_u64()
        .ok_or_else(|| ReportError::new("PERSONAL_CALL_RECORD_INVALID", invalid_message))
}

pub(crate) fn personal_calls_key(scope: &str, date: &str) -> String {
    format!("{PERSONAL_CALLS_PREFIX}{scope}:{date}")
}

pub(crate) fn personal_summary_key(scope: &str, date: &str) -> String {
    format!("{PERSONAL_SUMMARY_PREFIX}{scope}:{date}")
}

pub(crate) fn parse_utc(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|t| t.with_timezone(&Utc))
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f")
                .ok()
                .map(|t| t.and_utc())
        })
        .or_else(|| {
            text.parse::<NaiveDate>()
                .ok()?
                .and_hms_opt(0, 0, 0)
                .map(|t| t.and_utc())
        })
}

pub(crate) fn checked_summary(text: &str, date: &str) -> Result<Value, ReportError> {
    let invalid = || ReportError::new("PERSONAL_RECOVERY_INVALID", "历史日报摘要结构无效");
    let mut summary = crate::infra::json::read_frozen_report_json(text).map_err(|_| invalid())?;
    if !summary.is_object()
        || crate::infra::json::frozen_number(&summary).is_some()
        || crate::types::parse_date(date).is_err()
        || summary
            .get("target_date")
            .is_some_and(|v| v.as_str() != Some(date))
        || ["runs", "failures", "elapsed_ms_total", "calls"]
            .iter()
            .any(|key| summary.get(key).is_some_and(|v| !v.is_u64()))
    {
        return Err(invalid());
    }
    for (name, time) in [
        ("last_run", Some("last_created_at")),
        ("last_failure", Some("last_failure_at")),
        ("published", None),
    ] {
        let record = summary.get(name);
        if let Some(stamp) = time.and_then(|k| summary.get(k)) {
            if record.is_none() || stamp.as_str().and_then(parse_utc).is_none() {
                return Err(invalid());
            }
        }
        let Some(row) = record else { continue };
        if row["run_id"].as_str().is_none_or(|s| s.trim().is_empty()) {
            return Err(invalid());
        }
        if name == "last_failure" {
            if row
                .get("error_code")
                .is_some_and(|v| v.as_str().is_none_or(|s| s.trim().is_empty()))
            {
                return Err(invalid());
            }
            continue;
        }
        if (name == "last_run" && row.get("status").is_some_and(|v| !v.is_string()))
            || row
                .get("quality")
                .is_some_and(|v| !v.is_null() && !v.is_string())
            || row
                .get("elapsed_ms")
                .is_some_and(|v| !v.is_null() && !v.is_u64())
            || row
                .get("finished_at")
                .is_some_and(|v| !v.is_null() && v.as_str().and_then(parse_utc).is_none())
        {
            return Err(invalid());
        }
    }
    summary["target_date"] = serde_json::json!(date);
    Ok(summary)
}

pub(crate) fn is_personal_run_meta(metadata: &BTreeMap<String, String>, run_id: &str) -> bool {
    metadata
        .get(&personal_run_key(run_id))
        .is_some_and(|value| value == PERSONAL_RUN_MARKER)
}

pub(crate) fn schema_migrations_present(conn: &Connection) -> bool {
    conn.query_row("SELECT COUNT(*) FROM report_schema_migrations", [], |row| {
        row.get::<_, i64>(0)
    })
    .is_ok()
}

type DailyChoice = (Option<DateTime<Utc>>, String, bool);

fn latest_by_date(
    mut rows: rusqlite::Rows<'_>,
) -> Result<BTreeMap<String, DailyChoice>, ReportError> {
    let mut latest = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let (date, id, stamp, eligible): (String, String, Option<String>, bool) = row.try_into()?;
        let attempt = (stamp.as_deref().and_then(parse_utc), id, eligible);
        let winner = latest.entry(date).or_default();
        if attempt > *winner {
            *winner = attempt;
        }
    }
    Ok(latest)
}

fn publication_ids(
    conn: &Connection,
    target: Option<NaiveDate>,
) -> Result<Vec<String>, ReportError> {
    let predicate = if target.is_some() {
        "r.target_date=?2 AND (d.date IS NULL OR d.current_run_id=r.run_id)"
    } else {
        "d.date IS NULL"
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT r.target_date,r.run_id,r.created_at,1
         FROM report_runs r LEFT JOIN daily_reports d ON d.date=r.target_date
         WHERE r.scope_id=?1 AND {predicate} AND r.run_kind='report' AND r.status='succeeded' AND r.phase='published'"
    ))?;
    let date = target.map(|d| d.to_string());
    let values = std::iter::once(crate::types::DEFAULT_SCOPE_ID).chain(date.as_deref());
    let latest = latest_by_date(stmt.query(rusqlite::params_from_iter(values))?)?;
    Ok(latest.into_values().map(|(_, id, _)| id).collect())
}

pub(crate) fn published_daily_report(
    conn: &Connection,
    target: NaiveDate,
) -> Result<Option<PublishedDailyRow>, ReportError> {
    let Some(id) = publication_ids(conn, Some(target))?.pop() else {
        return Ok(None);
    };
    Ok(conn.query_row(
            "SELECT run_id,quality,output_path,expected_sha256,report_json FROM report_runs WHERE run_id=?",
            [id],
            |row| {
                Ok(PublishedDailyRow {
                    run_id: row.get(0)?,
                    quality: row.get(1)?,
                    output_path: row.get(2)?,
                    expected_sha256: row.get(3)?,
                    report_json: row.get(4)?,
                })
            },
        )
        .optional()?)
}

pub(crate) fn partial_daily_report_json(conn: &Connection, target: NaiveDate) -> Option<String> {
    conn.query_row(
        "SELECT r.report_json FROM report_runs r JOIN daily_reports d ON d.current_run_id=r.run_id WHERE d.date=? AND r.quality='partial'",
        [target.to_string()],
        |r| r.get(0),
    )
    .optional()
    .ok()
    .flatten()
}

pub(crate) fn active_report_runs(
    conn: &Connection,
    scope_id: &str,
    run_budget_seconds: u64,
    now: DateTime<Utc>,
) -> Result<Vec<(String, String)>, ReportError> {
    let mut statement = conn.prepare(
        "SELECT run_id,target_date,created_at FROM report_runs WHERE scope_id=?
         AND run_kind='report' AND status='running' AND finished_at IS NULL AND error_code IS NULL
         AND phase IN ('created','scanning','prepared','generating','db_committed')",
    )?;
    let rows = statement.query_map([scope_id], |row| row.try_into())?;
    let mut active = Vec::new();
    for row in rows {
        let (id, date, created_at): (String, String, String) = row?;
        if parse_utc(&created_at).is_some_and(|started| {
            (now - started)
                .to_std()
                .is_ok_and(|elapsed| elapsed.as_secs() < run_budget_seconds)
        }) {
            active.push((id, date));
        }
    }
    Ok(active)
}

pub(crate) fn run_attention_counts(
    conn: &Connection,
    now: DateTime<Utc>,
    active: &[(String, String)],
) -> Result<RunAttentionCounts, ReportError> {
    let cutoff = now - Duration::hours(24);
    let earliest = (cutoff - Duration::days(2)).format("%Y-%m-%d").to_string();
    let pending = pending_report_predicate(RESUMABLE_PHASES);
    let mut attempts = conn.prepare(&format!(
        "SELECT run_id,scope_id,target_date,created_at,
            ({pending}) AS pending,
            (status='failed' AND created_at>=?1) AS failed
         FROM report_runs WHERE pending OR failed ORDER BY rowid"
    ))?;
    let mut publications = conn.prepare(&format!(
        "SELECT CASE WHEN d.current_run_id=p.run_id THEN p.created_at END,
                COALESCE(p.finished_at,p.created_at)
         FROM report_runs p LEFT JOIN daily_reports d ON d.date=p.target_date
         WHERE p.scope_id=? AND p.target_date=? AND p.run_kind='report'
           AND p.status='succeeded' AND p.phase='published'
           AND (? OR d.current_run_id=p.run_id) AND {VALID_PUBLISHED_SUMMARY_PREDICATE}"
    ))?;
    let active: BTreeSet<_> = active.iter().map(|(id, _)| id).collect();
    let mut times = BTreeMap::new();
    let mut counts = RunAttentionCounts::default();
    for row in attempts.query_map([earliest], |row| row.try_into())? {
        let (id, scope, date, created, pending, failed): (
            String,
            String,
            String,
            String,
            bool,
            bool,
        ) = row?;
        let (current, latest) = match times.entry((scope, date, failed)) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let (scope, date, _) = entry.key();
                let mut current = None;
                let mut latest = None;
                for row in
                    publications.query_map(params![scope, date, failed], |row| row.try_into())?
                {
                    let (published, finished): (Option<String>, String) = row?;
                    current = current.or_else(|| published.as_deref().and_then(parse_utc));
                    latest = latest.max(parse_utc(&finished));
                }
                entry.insert((current, latest))
            }
        };
        let attempt = parse_utc(&created);
        if pending
            && !active.contains(&id)
            && current
                .zip(attempt)
                .is_none_or(|(published, at)| published <= at)
        {
            counts.pending += 1;
        }
        if let Some(at) = attempt.filter(|at| failed && *at >= cutoff) {
            if latest.is_some_and(|published| published > at) {
                counts.resolved_failures += 1;
            } else {
                counts.recent_failures += 1;
                if counts.failures.len() < 5 {
                    counts.failures.push(created);
                }
            }
        }
    }
    Ok(counts)
}

const MODEL_CHECK_PREFIX: &str = "model_check_success_v1:";

// 同一完整配置指纹只保留一个成功自检的运行 ID。凭据不含请求、响应或密钥。
pub(super) fn retain_model_check(
    tx: &Transaction<'_>,
    run_id: &str,
    replace: bool,
) -> Result<(), ReportError> {
    tx.execute(
        "INSERT INTO report_metadata(key,value)
         SELECT ?1 || config_fingerprint, run_id FROM report_runs
         WHERE run_id=?2 AND run_kind='model_check' AND status='succeeded'
         ON CONFLICT(key) DO UPDATE SET value=excluded.value WHERE ?3",
        params![MODEL_CHECK_PREFIX, run_id, replace],
    )?;
    Ok(())
}

fn open_task_history(
    path: &Path,
    busy_timeout: std::time::Duration,
) -> Result<Connection, ReportError> {
    crate::infra::sqlite::open_read_only(
        path,
        busy_timeout,
        "DATABASE_PATH_REDIRECTED",
        "DATABASE_MISSING",
    )
}

pub(crate) fn task_model_verified(
    path: &Path,
    fingerprint: impl FnOnce() -> Result<String, ReportError>,
) -> Result<bool, ReportError> {
    // 首次安装时尚无报告库。只在成功只读打开后计算指纹，以保留配置和路径错误的优先级。
    if !path.exists() {
        return Ok(false);
    }
    let conn = open_task_history(path, std::time::Duration::from_secs(5))?;
    has_verified_model_check(&conn, &fingerprint()?)
}

fn has_verified_model_check(
    conn: &Connection,
    config_fingerprint: &str,
) -> Result<bool, ReportError> {
    // 同一条只读查询先查凭据，未命中再查旧版明细，避免并发压缩时两次读取都落空。
    let key = format!("{MODEL_CHECK_PREFIX}{config_fingerprint}");
    Ok(conn
        .query_row(
            "SELECT value FROM report_metadata WHERE key=?1
             UNION ALL
             SELECT run_id FROM report_runs WHERE run_kind='model_check'
                AND status='succeeded' AND config_fingerprint=?2 LIMIT 1",
            params![key, config_fingerprint],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .is_some_and(|id| valid_run_id(&id)))
}

pub(crate) fn run_phase(path: &Path, run_id: &str) -> Result<String, ReportError> {
    let conn = open_task_history(path, std::time::Duration::from_secs(1))?;
    Ok(conn.query_row(
        "SELECT phase FROM report_runs WHERE run_id=?",
        [run_id],
        |row| row.get::<_, String>(0),
    )?)
}

fn recovery_statement(conn: &Connection) -> rusqlite::Result<Statement<'_>> {
    let personal = personal_run_predicate();
    let sql = format!(
        "WITH published AS MATERIALIZED ({CURRENT_PUBLICATIONS} AND p.scope_id=?1)
         SELECT r.date,r.run_id,NULL,1 FROM published r WHERE {personal}
         UNION ALL
         SELECT r.target_date,r.run_id,
            CASE WHEN r.status!='running' OR r.error_code IS NOT NULL OR r.report_json IS NOT NULL THEN r.created_at END,
            {personal} AND COALESCE(r.error_code,'')!='RUN_SUPERSEDED' AND
            (r.phase!='published' OR NOT EXISTS(SELECT 1 FROM daily_reports d WHERE d.date=r.target_date))
         FROM report_runs r WHERE r.scope_id=?1 AND r.run_kind='report'
            AND r.target_date NOT IN (SELECT date FROM published)"
    );
    conn.prepare(&sql)
}

pub(crate) fn visit_personal_recovery_candidates(
    conn: &Connection,
    scope: &str,
    mut visit: impl FnMut(PersonalRecoveryCandidateRow<'_>) -> Result<(), ReportError>,
) -> Result<(), ReportError> {
    let mut candidates = recovery_statement(conn)?;
    let latest = latest_by_date(candidates.query([scope])?)?;
    let ids: Vec<_> = latest
        .values()
        .filter_map(|(_, id, eligible)| eligible.then_some(id))
        .collect();
    let mut statement = conn.prepare(&format!(
        "SELECT r.target_date,r.run_id,r.report_json,r.error_code,
         (SELECT value FROM report_metadata WHERE key='{PERSONAL_CALLS_PREFIX}'||r.scope_id||':'||r.target_date),
         r.status='running' AND r.error_code IS NULL AND r.report_json IS NULL,
         r.phase='published' AND r.status='succeeded'
         FROM json_each(?1) chosen CROSS JOIN report_runs r ON r.run_id=chosen.value"
    ))?;
    let mut rows = statement.query([serde_json::to_string(&ids)?])?;
    while let Some(row) = rows.next()? {
        let target_date: String = row.get(0)?;
        visit(PersonalRecoveryCandidateRow {
            created_at: latest.get(&target_date).and_then(|v| v.0),
            retrying: row.get(5)?,
            published: row.get(6)?,
            target_date,
            run_id: row.get(1)?,
            report_json: row
                .get_ref(2)?
                .as_str_or_null()
                .map_err(rusqlite::Error::from)?,
            error_code: row.get(3)?,
            calls_budget_json: row.get(4)?,
        })?;
    }
    Ok(())
}

pub(crate) fn personal_failure_summaries(
    conn: &Connection,
    scope: &str,
) -> Result<Vec<Value>, ReportError> {
    let mut statement = conn.prepare(&format!(
        "SELECT substr(key,length(?1)+1),value FROM report_metadata WHERE substr(key,1,length(?1))=?1
         AND (json_extract(value,'$.last_failure') IS NOT NULL OR json_type(value,'$.last_failure_at') IS NOT NULL)
         AND NOT EXISTS(SELECT 1 FROM ({CURRENT_PUBLICATIONS}) d
                        WHERE d.date=substr(key,length(?1)+1) AND d.scope_id=?2)",
    ))?;
    let rows = statement.query_map(
        params![format!("{PERSONAL_SUMMARY_PREFIX}{scope}:"), scope],
        |r| r.try_into(),
    )?;
    rows.map(|row| {
        let (date, text): (String, String) = row?;
        checked_summary(&text, &date)
    })
    .collect()
}

pub(super) fn read_run(conn: &Connection, id: &str) -> Result<RunRecord, ReportError> {
    let value = query(conn, "SELECT * FROM report_runs WHERE run_id=?", [id])?
        .into_iter()
        .next()
        .ok_or_else(|| ReportError::new("RUN_NOT_FOUND", "运行记录不存在"))?;
    serde_json::from_value(value)
        .map_err(|_| ReportError::new("RUN_RECORD_INVALID", "运行记录结构无效"))
}

pub(super) fn has_current_publication(
    conn: &Connection,
    scope: &str,
    date: &str,
) -> Result<bool, ReportError> {
    Ok(conn.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM ({CURRENT_PUBLICATIONS}) WHERE scope_id=? AND date=?)"
        ),
        params![scope, date],
        |row| row.get(0),
    )?)
}

pub(super) fn daily_pointer(conn: &Connection, date: &str) -> Result<Option<String>, ReportError> {
    Ok(conn
        .query_row(
            "SELECT current_run_id FROM daily_reports WHERE date=?",
            [date],
            |row| row.get(0),
        )
        .optional()?
        .flatten())
}

pub(super) const COMPACTION_BATCH: usize = 128;

pub(super) fn prepare_compaction(conn: &Connection) -> Result<(), ReportError> {
    conn.execute_batch(
        "CREATE TEMP TABLE compaction_current(run_id TEXT PRIMARY KEY) WITHOUT ROWID;
         INSERT OR IGNORE INTO temp.compaction_current
         SELECT current_run_id FROM daily_reports WHERE current_run_id IS NOT NULL;",
    )?;
    let legacy = publication_ids(conn, None)?;
    if !legacy.is_empty() {
        conn.execute(
            "INSERT OR IGNORE INTO temp.compaction_current SELECT value FROM json_each(?)",
            [serde_json::to_string(&legacy)?],
        )?;
    }
    // 业务索引按范围和目标日分组，按创建时间翻页会反复扫描历史。只在本连接排一次队，
    // 大字段仍随批次读取并校验，写入前由调用方复核主库版本。
    let personal = personal_run_predicate();
    conn.execute_batch(&format!(
        "CREATE TEMP TABLE compaction_queue(
             created_at TEXT, run_id TEXT, rid INTEGER, PRIMARY KEY(created_at,run_id)
         ) WITHOUT ROWID;
         INSERT INTO temp.compaction_queue
         SELECT r.created_at,r.run_id,r.rowid FROM report_runs r
         WHERE {personal} AND (
             NOT EXISTS(SELECT 1 FROM report_metadata x WHERE x.key='{PERSONAL_COMPACTED_PREFIX}'||r.run_id)
             OR r.run_id NOT IN temp.compaction_current);"
    ))?;
    Ok(())
}

pub(crate) fn retention_runs(
    conn: &Connection,
    cursor: Option<&(String, String)>,
) -> Result<Vec<RunRecord>, ReportError> {
    let omitted = &["report_json", "markdown"];
    let rows = if let Some((created, id)) = cursor {
        let sql = format!(
            "SELECT r.* FROM temp.compaction_queue q CROSS JOIN report_runs r ON r.rowid=q.rid
             WHERE (q.created_at,q.run_id)>(?1,?2)
             ORDER BY q.created_at,q.run_id LIMIT {COMPACTION_BATCH}"
        );
        query_without_text(conn, &sql, params![created, id], omitted)?
    } else {
        query_without_text(
            conn,
            "SELECT * FROM report_runs ORDER BY run_id",
            [],
            omitted,
        )?
    };
    rows.into_iter()
        .map(|row| Ok(serde_json::from_value(row)?))
        .collect()
}

pub(crate) fn current_referenced_run_ids(
    conn: &Connection,
    runs: &[RunRecord],
) -> Result<BTreeSet<String>, ReportError> {
    let sql = format!(
        "SELECT current_run_id FROM daily_reports WHERE current_run_id IS NOT NULL
         UNION SELECT value FROM report_metadata WHERE key LIKE '{CURRENT_PERIOD_PREFIX}%'"
    );
    let mut current = conn
        .prepare(&sql)?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<BTreeSet<_>, _>>()?;
    for run in runs {
        if let Some(id) = &run.previous_run_id {
            current.insert(id.clone());
        }
    }
    Ok(current)
}

pub(crate) fn all_metadata(conn: &Connection) -> Result<BTreeMap<String, String>, ReportError> {
    Ok(conn
        .prepare("SELECT key,value FROM report_metadata")?
        .query_map([], |row| row.try_into())?
        .collect::<Result<BTreeMap<String, String>, _>>()?)
}

pub(crate) fn open_job_call_run_ids(
    conn: &Connection,
    oldest_open_job: i64,
    retained_calls: &BTreeSet<i64>,
) -> Result<BTreeSet<String>, ReportError> {
    let retained_calls_json = serde_json::to_string(retained_calls)?;
    let mut statement = conn.prepare(
        "SELECT run_id FROM report_model_calls
         WHERE call_id>?1 OR call_id IN (SELECT value FROM json_each(?2))
         UNION SELECT c.run_id FROM report_model_calls c
         JOIN report_metadata m ON m.key='backfill_state:'||json_extract(c.usage_json,'$.job_id')
         WHERE NOT EXISTS(SELECT 1 FROM report_metadata done
           WHERE done.key='backfill_complete:'||json_extract(c.usage_json,'$.job_id'))",
    )?;
    let rows = statement.query_map(params![oldest_open_job, retained_calls_json], |row| {
        row.get::<_, String>(0)
    })?;
    rows.collect::<Result<BTreeSet<_>, _>>().map_err(Into::into)
}

pub(super) fn delete_run_preserving_check(
    tx: &Transaction<'_>,
    run_id: &str,
) -> Result<(), ReportError> {
    // 兼容旧版自检，清理旧记录时不能覆盖后续自检的成功凭据。
    retain_model_check(tx, run_id, false)?;
    tx.execute("DELETE FROM report_runs WHERE run_id=?", [run_id])?;
    Ok(())
}

pub(crate) fn clear_run_snapshot_and_calls(
    conn: &mut Connection,
    run_id: &str,
    delete_run: bool,
) -> Result<bool, ReportError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let changed = clear_snapshot_refs(&tx, run_id)?;
    if delete_run {
        delete_run_preserving_check(&tx, run_id)?;
    }
    finish_optional_write(tx, changed || delete_run)?;
    Ok(delete_run)
}

pub(super) fn clear_snapshot_refs(tx: &Transaction<'_>, run_id: &str) -> Result<bool, ReportError> {
    let runs = tx.execute(
        "UPDATE report_runs SET snapshot_path=NULL,snapshot_sha256=NULL
         WHERE run_id=? AND (snapshot_path IS NOT NULL OR snapshot_sha256 IS NOT NULL)",
        [run_id],
    )?;
    let calls = tx.execute(
        "UPDATE report_model_calls SET request_path=NULL,request_sha256=NULL,response_path=NULL,response_sha256=NULL
         WHERE run_id=? AND (request_path IS NOT NULL OR request_sha256 IS NOT NULL
                       OR response_path IS NOT NULL OR response_sha256 IS NOT NULL)",
        [run_id],
    )?;
    Ok(runs + calls > 0)
}

pub(crate) fn pending_personal_runs_with_unresolved_calls(
    conn: &Connection,
    scope_id: &str,
) -> Result<Vec<UnresolvedPersonalRunRow>, rusqlite::Error> {
    let personal = personal_run_predicate();
    let pending = pending_report_predicate(MODEL_INPUT_PHASES);
    let sql = format!(
        "SELECT r.run_id, r.snapshot_path, r.snapshot_sha256
         FROM report_runs r
         WHERE r.scope_id=?1 AND {pending} AND {personal}
           AND NOT EXISTS (
               SELECT 1 FROM ({CURRENT_PUBLICATIONS}) published
               WHERE published.date=r.target_date AND published.scope_id=r.scope_id
           )
           AND EXISTS (
               SELECT 1 FROM report_model_calls c
               WHERE c.generation_id=r.generation_id AND c.status IN ('unknown','reserved')
                 AND NOT EXISTS (
                     SELECT 1 FROM report_model_calls s
                     WHERE s.generation_id=c.generation_id AND s.request_fingerprint=c.request_fingerprint
                       AND s.status='succeeded'
                 )
           )
         ORDER BY r.target_date, r.created_at, r.run_id"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([scope_id], |row| {
        Ok(UnresolvedPersonalRunRow {
            run_id: row.get(0)?,
            snapshot: snapshot_from_columns::<String>(row.get(1)?, row.get(2)?),
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>()
}

pub(crate) fn managed_search_revision(
    snapshot: &Transaction<'_>,
) -> rusqlite::Result<Option<String>> {
    let installed = snapshot
        .prepare("SELECT name,sql FROM main.sqlite_schema WHERE type='trigger' AND name GLOB 'search_revision_*'")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<BTreeMap<String, String>, _>>()?;
    if !SEARCH_REVISION_TRIGGERS
        .iter()
        .all(|(name, sql)| installed.get(name) == Some(sql))
    {
        return Ok(None);
    }
    // A drop/recreate of the same trigger definitions also changes the schema cookie.
    snapshot
        .query_row(
            "SELECT d.value || ':' || r.value || ':' || s.schema_version
         FROM report_metadata d, report_metadata r, pragma_schema_version s
         WHERE d.key=?1 AND r.key=?2
           AND length(d.value)=32 AND d.value NOT GLOB '*[^0-9a-f]*'
           AND length(r.value)=32 AND r.value NOT GLOB '*[^0-9a-f]*'",
            SEARCH_REVISION_KEYS,
            |row| row.get(0),
        )
        .optional()
}

impl ReportTable {
    pub(crate) fn search_stats(
        &self,
        snapshot: &Transaction<'_>,
    ) -> rusqlite::Result<Option<(i64, Option<String>)>> {
        let columns: BTreeSet<String> = snapshot
            .prepare(&format!("PRAGMA table_info({})", self.name))?
            .query_map([], |row| row.get(1))?
            .collect::<Result<_, _>>()?;
        if !columns.contains(self.key) || !columns.contains("raw_json") {
            return Ok(None);
        }
        let max_expression = if columns.contains("updated_at") {
            "CAST(MAX(updated_at) AS TEXT)"
        } else {
            "NULL"
        };
        snapshot
            .query_row(
                &format!("SELECT COUNT(*), {max_expression} FROM {}", self.name),
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map(Some)
    }

    pub(crate) fn select_report_json<'conn>(
        &self,
        snapshot: &'conn Transaction<'_>,
    ) -> rusqlite::Result<Statement<'conn>> {
        snapshot.prepare(&format!(
            "SELECT {}, raw_json FROM {} ORDER BY {}",
            self.key, self.name, self.key
        ))
    }
}

impl Store {
    pub fn get(&self, id: &str) -> Result<RunRecord, ReportError> {
        read_run(&self.connection()?, id)
    }

    pub fn list_runs(&self, date: Option<&str>, limit: u32) -> Result<Vec<Value>, ReportError> {
        query(&self.connection()?, "SELECT run_id,target_date,run_kind,phase,status,quality,error_code,created_at,updated_at
            FROM report_runs WHERE rowid IN (
                SELECT rowid FROM report_runs INDEXED BY idx_report_runs_business_key
                WHERE (?1 IS NULL OR target_date=?1) ORDER BY created_at DESC,run_id LIMIT ?2
            ) ORDER BY created_at DESC,run_id", params![date,limit.clamp(1,500)])
    }

    pub fn pending(&self, date: Option<&str>) -> Result<Vec<RunRecord>, ReportError> {
        let target = if date.is_some() {
            " AND target_date=?"
        } else {
            ""
        };
        let pending = pending_report_predicate(RESUMABLE_PHASES);
        let sql = format!(
            "SELECT * FROM report_runs WHERE scope_id=?{target} AND {pending}
             ORDER BY CASE WHEN phase='db_committed' THEN 0 ELSE 1 END,created_at,run_id"
        );
        let values = std::iter::once(crate::types::DEFAULT_SCOPE_ID).chain(date);
        query(
            &self.connection()?,
            &sql,
            rusqlite::params_from_iter(values),
        )?
        .into_iter()
        .map(|value| serde_json::from_value(value).map_err(Into::into))
        .collect()
    }

    pub(crate) fn model_call_count(&self, id: &str) -> Result<u64, ReportError> {
        Ok(self.connection()?.query_row(
            "SELECT count(*) FROM report_model_calls WHERE run_id=?",
            [id],
            |row| row.get::<_, i64>(0),
        )? as u64)
    }

    pub fn calls(&self, id: &str) -> Result<Vec<Value>, ReportError> {
        query(
            &self.connection()?,
            "SELECT * FROM report_model_calls WHERE run_id=? ORDER BY call_id",
            [id],
        )
    }

    pub fn successful_call(
        &self,
        generation_id: &str,
        request_fingerprint: &str,
    ) -> Result<Option<Value>, ReportError> {
        Ok(query(&self.connection()?, "SELECT * FROM report_model_calls WHERE generation_id=? AND request_fingerprint=? AND status='succeeded' ORDER BY call_id DESC LIMIT 1", params![generation_id,request_fingerprint])?.into_iter().next())
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use crate::{store::SCHEMA, types::DEFAULT_SCOPE_ID};
    use rusqlite::StatementStatus;

    fn history(days: i32) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute(
            "WITH RECURSIVE dates(day) AS (VALUES(1) UNION ALL SELECT day+1 FROM dates WHERE day<?)
             INSERT INTO report_runs(run_id,scope_id,target_date,timezone,context_json,config_fingerprint,
                 generation_id,phase,status,created_at,updated_at)
             SELECT printf('%032x',day),'personal_work',date('2020-01-01','+'||day||' days'),'Asia/Shanghai',
                 '{}','config',day,'published','succeeded','2025-01-01','2025-01-01' FROM dates",
            [days],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO report_metadata SELECT ?1||run_id,?2 FROM report_runs",
            params![PERSONAL_RUN_PREFIX, PERSONAL_RUN_MARKER],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO daily_reports(date,completed_work,work_summary,next_plan,raw_json,current_run_id)
             SELECT target_date,'','','','{}',run_id FROM report_runs",
            [],
        )
        .unwrap();
        conn
    }

    #[test]
    fn task_verification_only_requests_a_fingerprint_after_opening_existing_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let unexpected =
            || -> Result<String, ReportError> { panic!("must not calculate the fingerprint") };
        assert!(!task_model_verified(&path, unexpected).unwrap());
        assert!(!path.exists());
        assert_eq!(
            task_model_verified(dir.path(), unexpected)
                .unwrap_err()
                .code,
            "DATABASE_MISSING"
        );
        Connection::open(&path).unwrap();
        let error = task_model_verified(&path, || {
            Err(ReportError::new("TEST_INVALID_CONFIG", "无效配置"))
        })
        .unwrap_err();
        assert_eq!(error.code, "TEST_INVALID_CONFIG");
    }

    #[test]
    fn retention_only_preserves_successful_legacy_model_checks() {
        let mut conn = history(4);
        conn.execute_batch(
            "DELETE FROM daily_reports;
             UPDATE report_runs SET config_fingerprint='fp'||rowid;
             UPDATE report_runs SET run_kind='model_check',phase='preview' WHERE rowid IN (1,2);
             UPDATE report_runs SET status='failed' WHERE rowid=2;
             UPDATE report_runs SET run_kind='preview',phase='preview' WHERE rowid=3;",
        )
        .unwrap();
        let before = conn.total_changes();
        assert!(has_verified_model_check(&conn, "fp1").unwrap());
        assert_eq!(conn.total_changes(), before);
        for n in 1..=4 {
            let id = format!("{n:032x}");
            clear_run_snapshot_and_calls(&mut conn, &id, true).unwrap();
            assert_eq!(
                has_verified_model_check(&conn, &format!("fp{n}")).unwrap(),
                n == 1
            );
        }
        conn.execute(
            "UPDATE report_metadata SET value='succeeded' WHERE key=?",
            [format!("{MODEL_CHECK_PREFIX}fp1")],
        )
        .unwrap();
        assert!(!has_verified_model_check(&conn, "fp1").unwrap());
    }

    #[test]
    fn repeated_attempts_compare_current_creation_and_latest_success_separately() {
        let conn = history(256);
        conn.execute_batch(
            "DELETE FROM daily_reports WHERE date!='2020-01-02';
             UPDATE report_runs SET target_date='2020-01-02', created_at='2026-12-11T16:00:00Z',
                finished_at='2026-12-12T00:00:00+08:00';
             UPDATE report_runs SET finished_at='2026-12-11T16:00:00.000001Z' WHERE rowid=128;
             UPDATE report_runs SET status='failed',phase='prepared' WHERE rowid>128;",
        )
        .unwrap();
        let at: DateTime<Utc> = "2026-12-12T16:00:00Z".parse().unwrap();
        let active = [(format!("{:032x}", 140), "2020-01-02".to_owned())];
        let check = || run_attention_counts(&conn, at, &active).unwrap();
        let counts = check();
        assert_eq!(
            (
                counts.pending,
                counts.resolved_failures,
                counts.recent_failures
            ),
            (127, 128, 0)
        );
        conn.execute(
            "UPDATE report_runs SET report_json=? WHERE rowid=128",
            [r#"{"schema_version":6,"items":[]}"#],
        )
        .unwrap();
        let counts = check();
        assert_eq!(
            (
                counts.pending,
                counts.resolved_failures,
                counts.recent_failures
            ),
            (127, 0, 128)
        );
        assert_eq!(counts.failures, vec!["2026-12-11T16:00:00Z"; 5]);
        conn.execute(
            "UPDATE report_runs SET created_at='2026-12-12T00:00:00.000002+08:00' WHERE rowid=1",
            [],
        )
        .unwrap();
        let counts = check();
        assert_eq!(
            (
                counts.pending,
                counts.resolved_failures,
                counts.recent_failures
            ),
            (0, 0, 128)
        );
    }

    #[test]
    fn compacted_failures_require_an_exact_scope_and_a_current_publication() {
        let conn = history(1);
        let day = "2020-01-02";
        let summary = r#"{"target_date":"2020-01-02","last_failure":{"run_id":"failed"}}"#;
        for scope in [DEFAULT_SCOPE_ID, "personalXwork"] {
            conn.execute(
                "INSERT INTO report_metadata VALUES(?,?)",
                params![personal_summary_key(scope, day), summary],
            )
            .unwrap();
        }
        assert!(personal_failure_summaries(&conn, DEFAULT_SCOPE_ID)
            .unwrap()
            .is_empty());
        conn.execute("UPDATE daily_reports SET current_run_id=NULL", [])
            .unwrap();
        assert_eq!(
            personal_failure_summaries(&conn, DEFAULT_SCOPE_ID).unwrap(),
            [serde_json::from_str::<Value>(summary).unwrap()]
        );
        assert!(personal_failure_summaries(&conn, "personal%")
            .unwrap()
            .is_empty());
    }

    #[test]
    fn recovery_does_not_rescan_every_publication_per_run() {
        let days = 256;
        let conn = history(days);
        let mut statement = recovery_statement(&conn).unwrap();
        let count = statement
            .query_map([DEFAULT_SCOPE_ID], |_| Ok(()))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
            .len();
        assert_eq!(count, days as usize);
        let scanned = statement.get_status(StatementStatus::FullscanStep);
        assert_eq!(statement.get_status(StatementStatus::Sort), 0);
        println!("{scanned} full scan steps for {days} dates");
        assert!(
            scanned <= 4 * days,
            "{scanned} full scan steps for {days} dates"
        );
    }

    #[test]
    fn compaction_pages_do_not_rescan_the_entire_history() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let steps = |total| {
            let conn = history(total);
            let ticks = Arc::new(AtomicUsize::new(0));
            let count = Arc::clone(&ticks);
            conn.progress_handler(
                100,
                Some(move || {
                    count.fetch_add(1, Ordering::Relaxed);
                    false
                }),
            )
            .unwrap();
            prepare_compaction(&conn).unwrap();
            let mut cursor = (String::new(), String::new());
            let mut seen = 0;
            loop {
                let rows = retention_runs(&conn, Some(&cursor)).unwrap();
                seen += rows.len();
                let Some(last) = rows.last() else { break };
                cursor = (last.created_at.clone(), last.run_id.clone());
            }
            assert_eq!(seen, total as usize);
            ticks.load(Ordering::Relaxed)
        };
        // 只对比同一 SQLite 版本的指令增长率，不依赖测试机的计时精度。
        let small = steps(256);
        let large = steps(4096);
        eprintln!("SQLite ticks for 256 / 4096 runs: {small} / {large}");
        assert!(large <= 24 * small);
    }

    #[test]
    fn maintenance_and_run_lists_page_equal_timestamps_without_projecting_bodies() {
        let total = COMPACTION_BATCH * 4 + 1;
        let conn = history(total as i32);
        prepare_compaction(&conn).unwrap();
        conn.execute(
            "UPDATE report_runs SET report_json='{}',markdown=printf('%02048d',rowid),updated_at='changed'",
            [],
        ).unwrap();
        let mut cursor = (String::new(), String::new());
        let mut ids = Vec::new();
        for expected in [
            COMPACTION_BATCH,
            COMPACTION_BATCH,
            COMPACTION_BATCH,
            COMPACTION_BATCH,
            1,
            0,
        ] {
            let rows = retention_runs(&conn, Some(&cursor)).unwrap();
            assert_eq!(rows.len(), expected);
            for row in rows {
                cursor = (row.created_at, row.run_id.clone());
                ids.push(row.run_id);
            }
        }
        assert_eq!(
            ids,
            (1..=total)
                .map(|number| format!("{number:032x}"))
                .collect::<Vec<_>>()
        );
        assert_eq!(retention_runs(&conn, None).unwrap().len(), total);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runs.sqlite3");
        conn.execute("VACUUM INTO ?", [path.to_str().unwrap()])
            .unwrap();
        let store = Store { path };
        let list = store.list_runs(None, u32::MAX).unwrap();
        assert_eq!(list.len(), 500);
        for (record, id) in list.iter().zip(ids.iter()) {
            assert_eq!(record["run_id"].as_str(), Some(id.as_str()));
            assert_eq!(record["updated_at"], "changed");
            assert!(record.get("markdown").is_none() && record.get("report_json").is_none());
        }
        assert_eq!(store.list_runs(None, 0).unwrap(), list[..1]);
        assert_eq!(store.list_runs(Some("2020-01-03"), 10).unwrap(), list[1..2]);
        assert!(store.list_runs(Some("2020-01-01"), 10).unwrap().is_empty());
    }

    #[test]
    fn invalid_pointer_does_not_duplicate_the_latest_failure() {
        let conn = history(2);
        conn.execute_batch(
            "DELETE FROM daily_reports WHERE date='2020-01-03';
             UPDATE report_runs SET target_date='2020-01-02', status='failed',phase='generating',
                    error_code='MODEL_TIMEOUT';",
        )
        .unwrap();
        let mut ids = Vec::new();
        visit_personal_recovery_candidates(&conn, DEFAULT_SCOPE_ID, |row| {
            ids.push(row.run_id);
            Ok(())
        })
        .unwrap();
        assert_eq!(ids, [format!("{:032x}", 2)]);
    }

    #[test]
    fn recovery_keeps_current_pointers_and_the_latest_unpublished_attempt() {
        let conn = history(5);
        conn.execute_batch(
            "UPDATE daily_reports SET current_run_id=NULL WHERE date='2020-01-02';
             UPDATE daily_reports SET current_run_id=printf('%032x',3) WHERE date='2020-01-03';
             DELETE FROM daily_reports WHERE date IN ('2020-01-05','2020-01-06');
             UPDATE report_runs SET target_date='2020-01-05',status='failed',phase='generating'
                WHERE target_date='2020-01-06';",
        )
        .unwrap();
        let ids = || {
            let mut ids = Vec::new();
            visit_personal_recovery_candidates(&conn, DEFAULT_SCOPE_ID, |row| {
                ids.push(row.run_id);
                Ok(())
            })
            .unwrap();
            ids
        };
        assert_eq!(ids(), [format!("{:032x}", 3), format!("{:032x}", 5)]);
        conn.execute(
            "UPDATE report_runs SET error_code='RUN_SUPERSEDED' WHERE run_id=printf('%032x',5)",
            [],
        )
        .unwrap();
        assert_eq!(ids(), [format!("{:032x}", 3)]);
    }
}
