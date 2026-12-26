use super::calls::INTERRUPT_RESERVED_CALLS;
use super::core::{
    changed_one, finish_optional_write, metadata, query, timestamp, write_transaction, RunRecord,
    Store, FIRST_TARGET_DATE_KEY, PERSONAL_RUN_MARKER,
};
use super::queries::{
    daily_pointer, parse_utc, personal_run_key, personal_run_predicate, read_run,
    retain_model_check, MODEL_INPUT_PHASES, RESUMABLE_PHASES, RESUMABLE_STATUS,
};
use crate::{
    infra::{
        json::{
            canonical_json, digest, encode_publication, frozen_report_json, read_frozen_report_json,
        },
        locking::ReportLock,
    },
    reports::personal::PersonalReport,
    snapshots::{SnapshotRef, PERSONAL_MATERIALS},
    types::{parse_date, snapshot_relative_path, RunContext, RunPhase},
    ReportError,
};
use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::Value;
use std::{borrow::Borrow, collections::BTreeMap};

pub struct StagedReport<'a> {
    pub report: &'a Value,
    pub markdown: &'a str,
    pub output_path: &'a str,
    pub publication_fingerprint: &'a str,
}

impl RunRecord {
    pub(crate) fn check_publication_conflict(&self) -> Result<(), ReportError> {
        if self.error_code.as_deref() == Some("OUTPUT_CONFLICT_CAPTURED") {
            return Err(ReportError::new(
                "OUTPUT_CONFLICT_CAPTURED",
                "替换期间的外部修改已保存，需先处理冲突",
            ));
        }
        Ok(())
    }
}

fn insert_sources<T: Borrow<Value>>(
    conn: &Connection,
    id: &str,
    sources: impl Iterator<Item = serde_json::Result<T>>,
) -> Result<(), ReportError> {
    let mut insert = conn
        .prepare("INSERT INTO report_run_sources(run_id,source_id,metadata_json) VALUES (?,?,?)")?;
    for source in sources {
        let source = source?;
        let source = source.borrow();
        let source_id = source["source_id"]
            .as_str()
            .ok_or_else(|| ReportError::new("SOURCE_INVALID", "来源缺少身份"))?;
        insert.execute(params![id, source_id, source.to_string()])?;
    }
    Ok(())
}

fn validate_report(
    context_json: &str,
    report: &Value,
    markdown: &str,
    original: Option<&PersonalReport>,
) -> Result<(), ReportError> {
    if markdown.is_empty() || markdown.contains('\r') || markdown.starts_with('\u{feff}') {
        return Err(ReportError::new(
            "REPORT_MARKDOWN_INVALID",
            "正文须为非空 UTF-8 文本、LF 换行且无 BOM",
        ));
    }
    let context: RunContext = serde_json::from_str(context_json)?;
    context.validate()?;
    let start = report["window_start_utc"]
        .as_str()
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok());
    if report["date"].as_str() != Some(context.target_date.to_string().as_str())
        || start.map(|value| value.with_timezone(&Utc)) != Some(context.window_start_utc)
        || !matches!(report["schema_version"].as_u64(), Some(2..=6))
        || !matches!(
            report["quality"].as_str(),
            Some("complete" | "partial" | "no_changes")
        )
        || !report["sources"].is_array()
    {
        return Err(ReportError::new(
            "REPORT_CONTEXT_MISMATCH",
            "报告与冻结日期或格式不一致",
        ));
    }
    if matches!(report["schema_version"].as_u64(), Some(5 | 6)) {
        match original {
            Some(personal) => personal.validate_output(markdown)?,
            None => PersonalReport::deserialize(report)?.validate_output(markdown)?,
        }
    }
    Ok(())
}

impl Store {
    pub fn current(&self, date: &str) -> Result<Option<RunRecord>, ReportError> {
        query(&self.connection()?, "SELECT r.* FROM report_runs r JOIN daily_reports d ON d.current_run_id=r.run_id WHERE d.date=?", [date])?
            .into_iter().next().map(|value| serde_json::from_value(value).map_err(Into::into)).transpose()
    }

    pub fn stage_report(
        &self,
        id: &str,
        staged: &StagedReport<'_>,
        now: DateTime<Utc>,
    ) -> Result<(), ReportError> {
        self.stage(id, staged, now, None)
    }

    pub(crate) fn stage_personal(
        &self,
        id: &str,
        report: &PersonalReport,
        markdown: &str,
        output_path: &str,
        (input, template): (&str, &str),
        now: DateTime<Utc>,
    ) -> Result<(), ReportError> {
        let value = serde_json::to_value(report)?;
        let (stored, fingerprint) = encode_publication(&value, input, template)?;
        let staged = StagedReport {
            report: &value,
            markdown,
            output_path,
            publication_fingerprint: &fingerprint,
        };
        // 三种表示在同一入口生成，事务内校验原报告，避免再反序列化全部依据。
        self.stage(id, &staged, now, Some((report, stored.get())))
    }

    fn stage(
        &self,
        id: &str,
        staged: &StagedReport<'_>,
        now: DateTime<Utc>,
        encoded: Option<(&PersonalReport, &str)>,
    ) -> Result<(), ReportError> {
        write_transaction(&mut self.connection()?, |tx| {
            let run = read_run(tx, id)?;
            if run.run_kind != "report"
                || !matches!(run.phase, RunPhase::Prepared | RunPhase::Generating)
                || !matches!(run.status, super::core::RunStatus::Running)
            {
                return Err(ReportError::new("RUN_PHASE_INVALID", "报告尚未准备好提交"));
            }
            validate_report(
                &run.context_json,
                staged.report,
                staged.markdown,
                encoded.map(|(report, _)| report),
            )?;
            let stored = match encoded {
                Some((_, text)) => std::borrow::Cow::Borrowed(text),
                None => std::borrow::Cow::Owned(frozen_report_json(staged.report)?),
            };
            let previous: Option<(String, String)> = tx
                .query_row(
                    "SELECT r.run_id,r.expected_sha256 FROM daily_reports d JOIN report_runs r ON r.run_id=d.current_run_id WHERE d.date=?",
                    [&run.target_date],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            tx.execute(
                "UPDATE report_runs SET phase='db_committed',quality=?,report_json=?,markdown=?,expected_sha256=?,previous_sha256=?,previous_run_id=?,output_path=?,publication_fingerprint=?,updated_at=? WHERE run_id=?",
                params![
                    staged.report["quality"].as_str(),
                    stored,
                    staged.markdown,
                    digest(staged.markdown.as_bytes()),
                    previous.as_ref().map(|value| &value.1),
                    previous.as_ref().map(|value| &value.0),
                    staged.output_path,
                    staged.publication_fingerprint,
                    timestamp(now),
                    id,
                ],
            )?;
            tx.execute("DELETE FROM report_run_sources WHERE run_id=?", [id])?;
            insert_sources(
                tx,
                id,
                staged.report["sources"].as_array().unwrap().iter().map(Ok),
            )
        })
    }

    pub fn mark_published(
        &self,
        id: &str,
        verified_sha256: &str,
        now: DateTime<Utc>,
    ) -> Result<(), ReportError> {
        self.confirm_publication(id, verified_sha256, now, None, None)
    }

    pub(crate) fn confirm_publication(
        &self,
        id: &str,
        verified_sha256: &str,
        now: DateTime<Utc>,
        observed: Option<&RunRecord>,
        checked: Option<&PersonalReport>,
    ) -> Result<(), ReportError> {
        write_transaction(&mut self.connection()?, |tx| {
            let run = read_run(tx, id)?;
            run.check_publication_conflict()?;
            if run.phase != RunPhase::DbCommitted
                || run.expected_sha256.as_deref() != Some(verified_sha256)
                || observed.is_some_and(|prior| prior != &run)
            {
                return Err(ReportError::new(
                    "PUBLICATION_NOT_VERIFIED",
                    "正文发布校验未通过",
                ));
            }
            if let Some(period) = run.stored_period()? {
                period.mark_published(tx, now)?;
            } else {
                mark_daily_published(tx, &run, now, observed.and(checked))?;
            }
            tx.execute(
                "UPDATE report_runs SET phase='published',status='succeeded',error_code=NULL,updated_at=?,finished_at=? WHERE run_id=?",
                params![timestamp(now), timestamp(now), id],
            )?;
            Ok(())
        })
    }

    pub fn finish_preview(
        &self,
        id: &str,
        report: &Value,
        markdown: &str,
        now: DateTime<Utc>,
    ) -> Result<(), ReportError> {
        write_transaction(&mut self.connection()?, |tx| {
            let run = read_run(tx, id)?;
            if run.run_kind != "preview" {
                return Err(ReportError::new(
                    "RUN_PHASE_INVALID",
                    "当前运行不是报告预览",
                ));
            }
            validate_report(&run.context_json, report, markdown, None)?;
            let count = tx.execute(
                "UPDATE report_runs SET phase='preview',status='succeeded',quality=?,report_json=?,markdown=?,expected_sha256=?,updated_at=?,finished_at=? WHERE run_id=? AND status='running'",
                params![
                    report["quality"].as_str(),
                    frozen_report_json(report)?,
                    markdown,
                    digest(markdown.as_bytes()),
                    timestamp(now),
                    timestamp(now),
                    id,
                ],
            )?;
            changed_one(count, "RUN_PHASE_INVALID")
        })
    }

    pub fn finish_scan_preview(
        &self,
        id: &str,
        quality: &str,
        now: DateTime<Utc>,
    ) -> Result<(), ReportError> {
        changed_one(self.connection()?.execute("UPDATE report_runs SET status='succeeded',quality=?,updated_at=?,finished_at=? WHERE run_id=? AND run_kind='preview' AND phase='prepared' AND status='running'",params![quality,timestamp(now),timestamp(now),id])?,"RUN_PHASE_INVALID")
    }

    pub fn finish_model_check(
        &self,
        id: &str,
        result: &Value,
        now: DateTime<Utc>,
    ) -> Result<(), ReportError> {
        // 自检结果与可跨部署复用的凭据必须同时提交，失败时一起回滚。
        write_transaction(&mut self.connection()?, |tx| {
            changed_one(
                tx.execute(
                    &format!(
                        "UPDATE report_runs SET phase='preview',status='succeeded',quality='complete',
                    report_json=?1,updated_at=?2,finished_at=?2
                 WHERE run_id=?3 AND run_kind='model_check'
                    AND {MODEL_INPUT_PHASES} AND status='running'"
                    ),
                    params![result.to_string(), timestamp(now), id],
                )?,
                "RUN_PHASE_INVALID",
            )?;
            retain_model_check(tx, id, true)
        })
    }

    pub fn activate(&self, first: NaiveDate) -> Result<(), ReportError> {
        self.connection()?.execute(
            "INSERT OR IGNORE INTO report_metadata(key,value) VALUES (?,?)",
            params![FIRST_TARGET_DATE_KEY, first.to_string()],
        )?;
        Ok(())
    }

    pub fn missed_dates(&self, target: NaiveDate) -> Result<Vec<String>, ReportError> {
        let first = metadata(&self.connection()?, FIRST_TARGET_DATE_KEY)?;
        let Some(first) = first else {
            return Ok(vec![]);
        };
        let first = parse_date(&first)?;
        if first >= target {
            return Ok(vec![]);
        }
        Ok(self.reports_in_range(first, target - Duration::days(1))?.1)
    }

    pub fn list_reports(&self) -> Result<Vec<String>, ReportError> {
        let conn = self.connection()?;
        let mut stmt = conn.prepare("SELECT date FROM daily_reports ORDER BY date")?;
        let dates = stmt
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(dates)
    }

    pub fn reports_in_range(
        &self,
        start: NaiveDate,
        end: NaiveDate,
    ) -> Result<(Vec<Value>, Vec<String>), ReportError> {
        let conn = self.connection()?;
        let mut statement = conn.prepare(
            "SELECT d.date,d.raw_json,CASE WHEN d.schema_version=6 THEN r.markdown END,r.expected_sha256
             FROM daily_reports d LEFT JOIN report_runs r ON r.run_id=d.current_run_id
             WHERE d.date>=? AND d.date<=? ORDER BY d.date",
        )?;
        let mut rows = statement.query(params![start.to_string(), end.to_string()])?;
        let activation = metadata(&conn, FIRST_TARGET_DATE_KEY)?;
        let activation = activation.as_deref().map(parse_date).transpose()?;
        let mut reports = BTreeMap::new();
        while let Some(row) = rows.next()? {
            let date: String = row.get(0)?;
            let data = read_frozen_report_json(&row.get::<_, String>(1)?)?;
            let version = data["schema_version"].as_u64().unwrap_or(1);
            if !(1..=6).contains(&version) {
                return Err(ReportError::new(
                    "REPORT_SCHEMA_UNSUPPORTED",
                    "历史报告格式不支持",
                ));
            }
            if data["date"] != date {
                return Err(ReportError::new(
                    "REPORT_CONTEXT_MISMATCH",
                    "历史报告日期与数据库索引不一致",
                ));
            }
            if matches!(version, 5 | 6) {
                let report: crate::reports::personal::PersonalReport =
                    serde_json::from_value(data.clone())?;
                if version == 6 {
                    let markdown: String = row.get::<_, Option<String>>(2)?.ok_or_else(|| {
                        ReportError::new("PERSONAL_REPORT_INVALID", "详细日报缺少已保存的正文")
                    })?;
                    report.validate_output(&markdown)?;
                    if row.get::<_, Option<String>>(3)?.as_deref()
                        != Some(&digest(markdown.as_bytes()))
                    {
                        return Err(ReportError::new(
                            "STAGED_REPORT_HASH_MISMATCH",
                            "历史日报正文哈希不符",
                        ));
                    }
                } else {
                    report.validate()?;
                }
            }
            reports.insert(parse_date(&date)?, data);
        }
        let mut missing = Vec::new();
        let mut day = start;
        while day <= end {
            if !reports.contains_key(&day)
                && activation
                    .map(|first| day >= first)
                    .unwrap_or_else(|| day.weekday().number_from_monday() <= 5)
            {
                missing.push(day.to_string());
            }
            day += Duration::days(1);
        }
        Ok((reports.into_values().collect(), missing))
    }
}

fn mark_daily_published(
    tx: &Connection,
    run: &RunRecord,
    now: DateTime<Utc>,
    checked: Option<&PersonalReport>,
) -> Result<(), ReportError> {
    let id = &run.run_id;
    if daily_pointer(tx, &run.target_date)? != run.previous_run_id {
        return Err(ReportError::new(
            "PUBLICATION_VERSION_CHANGED",
            "正式版本在发布期间改变",
        ));
    }
    let raw = run
        .report_json
        .as_deref()
        .ok_or_else(|| ReportError::new("REPORT_NOT_STAGED", "缺少已提交正文"))?;
    let saved;
    let (version, kind) = if let Some(report) = checked {
        (
            i64::from(report.schema_version),
            report.report_kind.as_str(),
        )
    } else {
        saved = read_frozen_report_json(raw)?;
        let version = saved["schema_version"]
            .as_i64()
            .ok_or_else(|| ReportError::new("REPORT_SCHEMA_UNSUPPORTED", "报告格式无效"))?;
        (
            version,
            saved["report_kind"].as_str().unwrap_or("file_evidence"),
        )
    };
    tx.execute("INSERT INTO daily_reports(date,completed_work,work_summary,next_plan,raw_json,schema_version,report_kind,current_run_id) VALUES (?,'','','',?,?,?,?) ON CONFLICT(date) DO UPDATE SET completed_work='',work_summary='',next_plan='',raw_json=excluded.raw_json,schema_version=excluded.schema_version,report_kind=excluded.report_kind,current_run_id=excluded.current_run_id,updated_at=?",
        params![run.target_date,raw,version,kind,id,timestamp(now)])?;
    if run.regeneration_reason.is_some() {
        supersede_older_attempts(tx, run, now)?;
    }
    Ok(())
}

fn supersede_older_attempts(
    tx: &Connection,
    run: &RunRecord,
    now: DateTime<Utc>,
) -> Result<(), ReportError> {
    let Some(replacement) = parse_utc(&run.created_at) else {
        return Ok(());
    };
    let mut candidates = tx.prepare(&format!(
        "SELECT run_id,created_at FROM report_runs WHERE run_kind='report' AND scope_id=? AND target_date=?
         AND {RESUMABLE_PHASES} AND {RESUMABLE_STATUS} AND run_id!=?
         AND COALESCE(error_code,'')!='OUTPUT_CONFLICT_CAPTURED'"
    ))?;
    let mut rows = candidates.query(params![run.scope_id, run.target_date, run.run_id])?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next()? {
        if parse_utc(&row.get::<_, String>(1)?).is_some_and(|prior| prior <= replacement) {
            ids.push(row.get::<_, String>(0)?);
        }
    }
    tx.execute(
        "UPDATE report_runs SET status='cancelled',error_code='RUN_SUPERSEDED',updated_at=?1,finished_at=?1
         WHERE run_id IN (SELECT value FROM json_each(?2))", params![timestamp(now),serde_json::to_string(&ids)?]
    )?;
    Ok(())
}

impl Store {
    pub fn create(
        &self,
        context: &RunContext,
        kind: &str,
        generation_id: &str,
        reason: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<RunRecord, ReportError> {
        let conn = self.insert_run(context, kind, generation_id, reason, now, None)?;
        read_run(&conn, &context.run_id)
    }

    pub fn create_personal(
        &self,
        context: &RunContext,
        kind: &str,
        generation_id: &str,
        reason: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<RunRecord, ReportError> {
        if !["report", "preview", "model_check"].contains(&kind) {
            return Err(ReportError::new("RUN_KIND_INVALID", "个人运行类型无效"));
        }
        let conn = self.insert_run(context, kind, generation_id, reason, now, Some("created"))?;
        read_run(&conn, &context.run_id)
    }

    pub(crate) fn start_scan(
        &self,
        context: &RunContext,
        save: bool,
        reason: Option<&str>,
    ) -> Result<(), ReportError> {
        self.insert_run(
            context,
            if save { "report" } else { "preview" },
            &context.run_id,
            reason,
            context.started_at,
            Some("scanning"),
        )
        .map(drop)
    }

    fn insert_run(
        &self,
        context: &RunContext,
        kind: &str,
        generation_id: &str,
        reason: Option<&str>,
        now: DateTime<Utc>,
        personal_phase: Option<&str>,
    ) -> Result<Connection, ReportError> {
        context.validate()?;
        if !["report", "preview", "model_check", "weekly", "monthly"].contains(&kind) {
            return Err(ReportError::new("RUN_KIND_INVALID", "不支持的运行类型"));
        }
        let mut conn = self.connection()?;
        write_transaction(&mut conn, |tx| {
            let updated = if personal_phase == Some("scanning") {
                Utc::now()
            } else {
                now
            };
            tx.execute(
                "INSERT INTO report_runs(run_id,scope_id,target_date,timezone,run_kind,context_json,config_fingerprint,generation_id,regeneration_reason,created_at,updated_at,phase) VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
                params![
                    context.run_id,
                    context.scope_id,
                    context.target_date.to_string(),
                    context.timezone,
                    kind,
                    String::from_utf8(canonical_json(&serde_json::to_value(context)?)?).unwrap(),
                    context.config_fingerprint,
                    generation_id,
                    reason,
                    timestamp(now),
                    timestamp(updated),
                    personal_phase.unwrap_or("created"),
                ],
            )?;
            if personal_phase.is_some() {
                tx.execute(
                    "INSERT INTO report_metadata(key,value) VALUES(?,?)",
                    params![personal_run_key(&context.run_id), PERSONAL_RUN_MARKER],
                )?;
            }
            Ok(())
        })?;
        Ok(conn)
    }
    pub fn set_scanning(&self, id: &str, now: DateTime<Utc>) -> Result<(), ReportError> {
        let changed = self.connection()?.execute("UPDATE report_runs SET phase='scanning',updated_at=? WHERE run_id=? AND phase='created' AND status='running'", params![timestamp(now),id])?;
        changed_one(changed, "RUN_PHASE_INVALID")
    }

    pub fn prepare(
        &self,
        id: &str,
        snapshot: &SnapshotRef,
        fingerprint: &str,
        sources: &[Value],
        now: DateTime<Utc>,
    ) -> Result<(), ReportError> {
        self.prepare_sources(id, snapshot, fingerprint, sources.iter().map(Ok), now)
    }

    // 在同一事务内逐条序列化，避免为数千个材料块额外保留整份来源树。
    pub(crate) fn prepare_sources<T: Borrow<Value>>(
        &self,
        id: &str,
        snapshot: &SnapshotRef,
        fingerprint: &str,
        sources: impl Iterator<Item = serde_json::Result<T>>,
        now: DateTime<Utc>,
    ) -> Result<(), ReportError> {
        write_transaction(&mut self.connection()?, |tx| {
            let changed = tx.execute(
                "UPDATE report_runs SET phase='prepared',snapshot_path=?,snapshot_sha256=?,input_fingerprint=?,updated_at=? WHERE run_id=? AND phase IN ('created','scanning') AND status='running'",
                params![
                    snapshot.path,
                    snapshot.sha256,
                    fingerprint,
                    timestamp(now),
                    id,
                ],
            )?;
            changed_one(changed, "RUN_INPUT_ALREADY_FROZEN")?;
            insert_sources(tx, id, sources)
        })
    }

    pub(crate) fn freeze_personal_plan(
        &self,
        materials: &RunRecord,
        planned: &SnapshotRef,
        fingerprint: &str,
        now: DateTime<Utc>,
    ) -> Result<(), ReportError> {
        let changed = self.connection()?.execute(
            "UPDATE report_runs SET snapshot_path=?1,snapshot_sha256=?2,input_fingerprint=?3,updated_at=?4
             WHERE run_id=?5 AND phase='prepared' AND status='running'
               AND snapshot_path=?6 AND snapshot_sha256=?7 AND input_fingerprint=?8
               AND generation_id=?9 AND config_fingerprint=?10
               AND NOT EXISTS (SELECT 1 FROM report_model_calls WHERE generation_id=report_runs.generation_id)",
            params![planned.path, planned.sha256, fingerprint, timestamp(now), materials.run_id,
                materials.snapshot_sha256.as_deref().map(|sha| snapshot_relative_path(&materials.run_id, PERSONAL_MATERIALS, sha)),
                    materials.snapshot_sha256, materials.input_fingerprint,
                    materials.generation_id, materials.config_fingerprint],
        )?;
        changed_one(changed, "RUN_INPUT_ALREADY_FROZEN")
    }

    pub fn resume(&self, id: &str, now: DateTime<Utc>) -> Result<RunRecord, ReportError> {
        let mut conn = self.connection()?;
        write_transaction(&mut conn, |tx| {
            let changed = tx.execute(
                &format!("UPDATE report_runs SET status='running',
                error_code=CASE WHEN error_code='OUTPUT_CONFLICT_CAPTURED' THEN error_code ELSE NULL END,
                finished_at=NULL,updated_at=?
             WHERE run_id=? AND {RESUMABLE_PHASES} AND {RESUMABLE_STATUS}"),
                params![timestamp(now), id],
            )?;
            changed_one(changed, "RUN_NOT_RECOVERABLE")?;
            tx.execute(
                &format!("{INTERRUPT_RESERVED_CALLS} AND r.run_id=?"),
                params![timestamp(now), id],
            )?;
            Ok(())
        })?;
        self.get(id)
    }

    pub fn fail(
        &self,
        id: &str,
        code: &str,
        cancelled: bool,
        now: DateTime<Utc>,
    ) -> Result<(), ReportError> {
        self.connection()?.execute(
            "UPDATE report_runs SET status=?1,
            error_code=CASE WHEN error_code='OUTPUT_CONFLICT_CAPTURED' THEN error_code ELSE ?2 END,
            updated_at=?3,finished_at=?3 WHERE run_id=?4 AND status!='succeeded'",
            params![
                if cancelled { "cancelled" } else { "failed" },
                code,
                timestamp(now),
                id
            ],
        )?;
        Ok(())
    }

    pub fn recover_interrupted(
        &self,
        now: DateTime<Utc>,
        _lock: &ReportLock,
    ) -> Result<(), ReportError> {
        let mut conn = self.connection()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let personal = personal_run_predicate();
        let calls = tx.execute(
            &format!("{INTERRUPT_RESERVED_CALLS} AND {personal}"),
            [timestamp(now)],
        )?;
        let runs = tx.execute(
            &format!(
                "UPDATE report_runs AS r SET status='failed',error_code='RUN_INTERRUPTED',updated_at=?1,finished_at=?1
                 WHERE status='running' AND {personal} AND (phase IN ('created','scanning') OR run_kind!='report')"
            ),
            [timestamp(now)],
        )?;
        finish_optional_write(tx, calls + runs > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::new_run_id;

    #[test]
    fn a_bad_source_rolls_back_the_frozen_input_and_preceding_rows() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let id = new_run_id();
        let context = RunContext::new(id.clone(), now, now.date_naive(), String::new()).unwrap();
        store.start_scan(&context, true, None).unwrap();
        let before = store.get(&id).unwrap();
        let snapshot = SnapshotRef {
            path: "sample".into(),
            sha256: digest(b"sample"),
        };
        let rows = [
            serde_json::json!({"source_id":"first"}),
            serde_json::json!({}),
        ];
        let error = store
            .prepare_sources(
                &id,
                &snapshot,
                &snapshot.sha256,
                rows.into_iter().map(Ok),
                now,
            )
            .unwrap_err();
        assert_eq!(error.code, "SOURCE_INVALID");
        assert_eq!(store.get(&id).unwrap(), before);
        let count: i64 = store
            .connection()
            .unwrap()
            .query_row("SELECT count(*) FROM report_run_sources", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn explicit_resume_and_pending_reports_keep_distinct_eligibility() {
        use crate::store::{queries::run_attention_counts, RunStatus};
        let dir = tempfile::tempdir().unwrap();
        let now = parse_utc("2026-12-11T16:00:00Z").unwrap();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let ctx = RunContext::new(new_run_id(), now, now.date_naive(), String::new()).unwrap();
        store.start_scan(&ctx, true, None).unwrap();
        let conn = store.connection().unwrap();
        // 历史覆盖和预览不会被自动列出，显式按 ID 恢复仍沿用原来的规则。
        for (phase, status, kind, reason, error, list, resume) in [
            ("created", "running", "report", None, None, false, false),
            ("scanning", "failed", "report", None, None, false, false),
            ("prepared", "failed", "report", None, None, true, true),
            (
                "generating",
                "running",
                "report",
                None,
                Some("MODEL_TIMEOUT"),
                true,
                true,
            ),
            (
                "db_committed",
                "failed",
                "report",
                None,
                Some("OUTPUT_CONFLICT_CAPTURED"),
                true,
                true,
            ),
            ("published", "failed", "report", None, None, false, false),
            ("prepared", "succeeded", "report", None, None, false, false),
            (
                "prepared",
                "cancelled",
                "report",
                None,
                Some("RUN_SUPERSEDED"),
                false,
                false,
            ),
            (
                "prepared",
                "failed",
                "report",
                Some("coverage_publish:old"),
                None,
                false,
                true,
            ),
            ("prepared", "failed", "preview", None, None, false, true),
        ] {
            conn.execute(
                "UPDATE report_runs SET phase=?1,status=?2,run_kind=?3,regeneration_reason=?4,error_code=?5 WHERE run_id=?6",
                params![phase, status, kind, reason, error, ctx.run_id],
            ).unwrap();
            let before = store.get(&ctx.run_id).unwrap();
            assert_eq!(
                store.pending(None).unwrap().len(),
                usize::from(list),
                "{before:?}"
            );
            assert_eq!(
                run_attention_counts(&conn, now, &[]).unwrap().pending,
                usize::from(list),
                "{before:?}"
            );
            let result = store.resume(&ctx.run_id, now);
            if resume {
                let resumed = result.unwrap();
                assert_eq!(resumed.status, RunStatus::Running);
                assert_eq!(resumed.phase, before.phase);
                assert_eq!(
                    resumed.error_code.as_deref(),
                    error.filter(|e| *e == "OUTPUT_CONFLICT_CAPTURED")
                );
            } else {
                assert_eq!(result.unwrap_err().code, "RUN_NOT_RECOVERABLE");
                assert_eq!(store.get(&ctx.run_id).unwrap(), before);
            }
        }
    }

    #[test]
    fn regeneration_compares_instants_and_cannot_cancel_a_captured_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let instant = parse_utc("2026-12-11T16:00:00Z").unwrap();
        let store = Store::open(&dir.path().join("reports.sqlite3"), instant).unwrap();
        let conn = store.connection().unwrap();
        let make = |stamp: &str, error: Option<&str>| {
            let ctx = RunContext::new(new_run_id(), instant, instant.date_naive(), String::new())
                .unwrap();
            store.start_scan(&ctx, true, None).unwrap();
            conn.execute(
                "UPDATE report_runs SET phase='prepared',created_at=?,error_code=? WHERE run_id=?",
                params![stamp, error, ctx.run_id],
            )
            .unwrap();
            ctx.run_id
        };
        let earlier = make("2026-12-11T23:59:59.999999+08:00", None);
        let equal = make("2026-12-12T00:00:00+08:00", None);
        let later = make("2026-12-11T11:00:00.000001-05:00", None);
        let conflict = make("2026-12-11T01:00:00Z", Some("OUTPUT_CONFLICT_CAPTURED"));
        let unknown = make("?", None);
        let current = make("2026-12-11T16:00:00Z", None);
        supersede_older_attempts(&conn, &store.get(&current).unwrap(), instant).unwrap();
        for id in [earlier, equal] {
            assert_eq!(
                store.get(&id).unwrap().error_code.as_deref(),
                Some("RUN_SUPERSEDED")
            );
        }
        for id in [later, unknown, current] {
            assert!(store.get(&id).unwrap().error_code.is_none());
        }
        assert_eq!(
            store.get(&conflict).unwrap().error_code.as_deref(),
            Some("OUTPUT_CONFLICT_CAPTURED")
        );
    }

    #[test]
    fn publication_reuses_only_the_exact_validated_database_record() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let id = new_run_id();
        let context = RunContext::new(id.clone(), now, now.date_naive(), String::new()).unwrap();
        store.start_scan(&context, true, None).unwrap();
        let report = PersonalReport::from_selection(&context, "work", &Default::default());
        let text = "已核对";
        let sha = digest(text.as_bytes());
        let db = store.connection().unwrap();
        let raw = serde_json::to_string(&report).unwrap();
        db.execute("UPDATE report_runs SET phase='db_committed',markdown=?,report_json=?,expected_sha256=? WHERE run_id=?",
            params![text,raw,sha,id]).unwrap();
        let observed = store.get(&id).unwrap();
        let commit = || store.confirm_publication(&id, &sha, now, Some(&observed), Some(&report));
        db.execute(
            "UPDATE report_runs SET report_json='{}' WHERE run_id=?",
            [&id],
        )
        .unwrap();
        assert_eq!(commit().unwrap_err().code, "PUBLICATION_NOT_VERIFIED");
        assert_eq!(
            store
                .confirm_publication(&id, &sha, now, Some(&observed), None)
                .unwrap_err()
                .code,
            "PUBLICATION_NOT_VERIFIED"
        );
        db.execute(
            "UPDATE report_runs SET report_json=?,markdown='变更' WHERE run_id=?",
            params![raw, id],
        )
        .unwrap();
        assert_eq!(commit().unwrap_err().code, "PUBLICATION_NOT_VERIFIED");
        assert!(store.current(&report.date).unwrap().is_none());
        db.execute(
            "UPDATE report_runs SET markdown=? WHERE run_id=?",
            params![text, id],
        )
        .unwrap();
        commit().unwrap();
        let saved: (String, u32, String) = db
            .query_one(
                "SELECT raw_json,schema_version,report_kind FROM daily_reports WHERE date=?",
                [&report.date],
                |row| row.try_into(),
            )
            .unwrap();
        assert_eq!(saved, (raw, report.schema_version, report.report_kind));
    }

    #[test]
    fn scan_registration_is_atomic_and_public_creation_keeps_its_initial_phase() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc::now();
        let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
        let context =
            || RunContext::new(new_run_id(), now, now.date_naive(), String::new()).unwrap();
        let rejected = context();
        store
            .connection()
            .unwrap()
            .execute(
                "INSERT INTO report_metadata VALUES(?, '4')",
                [personal_run_key(&rejected.run_id)],
            )
            .unwrap();
        assert!(store.start_scan(&rejected, true, None).is_err());
        assert_eq!(
            store.get(&rejected.run_id).unwrap_err().code,
            "RUN_NOT_FOUND"
        );
        for save in [true, false] {
            let input = context();
            store.start_scan(&input, save, Some("核对")).unwrap();
            let row = store.get(&input.run_id).unwrap();
            assert_eq!(row.run_kind, if save { "report" } else { "preview" });
            assert_eq!(row.generation_id, input.run_id);
            assert_eq!(row.regeneration_reason.as_deref(), Some("核对"));
            assert_eq!(row.phase, RunPhase::Scanning);
            assert!(store.is_personal_run(&input.run_id).unwrap());
        }
        let input = context();
        let row = store
            .create_personal(&input, "report", &input.run_id, None, now)
            .unwrap();
        assert_eq!(row.phase, RunPhase::Created);
        store.set_scanning(&input.run_id, now).unwrap();
        assert_eq!(store.get(&input.run_id).unwrap().phase, RunPhase::Scanning);
    }
}
