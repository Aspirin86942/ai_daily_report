use super::core::{
    changed_one, metadata, query, timestamp, RunRecord, Store, FIRST_TARGET_DATE_KEY,
    PERSONAL_RUN_MARKER, PERSONAL_RUN_PREFIX,
};
use super::queries::{daily_pointer, personal_run_key, read_run};
use crate::{
    infra::{
        json::{canonical_json, digest, frozen_report_json, read_frozen_report_json},
        locking::ReportLock,
    },
    snapshots::{relative_path, SnapshotRef},
    types::{parse_date, RunContext, RunPhase},
    ReportError,
};
use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::Value;
use std::collections::BTreeMap;

pub struct StagedReport<'a> {
    pub report: &'a Value,
    pub markdown: &'a str,
    pub output_path: &'a str,
    pub publication_fingerprint: &'a str,
}

fn insert_sources(conn: &Connection, id: &str, sources: &[Value]) -> Result<(), ReportError> {
    for source in sources {
        let source_id = source["source_id"]
            .as_str()
            .ok_or_else(|| ReportError::new("SOURCE_INVALID", "来源缺少身份"))?;
        conn.execute(
            "INSERT INTO report_run_sources(run_id,source_id,metadata_json) VALUES (?,?,?)",
            params![id, source_id, source.to_string()],
        )?;
    }
    Ok(())
}

fn validate_report(context_json: &str, report: &Value, markdown: &str) -> Result<(), ReportError> {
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
        let personal: crate::reports::personal::PersonalReport =
            serde_json::from_value(report.clone())?;
        personal.validate_output(markdown)?;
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
        let mut conn = self.connection()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let run = read_run(&tx, id)?;
        if run.run_kind != "report"
            || !matches!(run.phase, RunPhase::Prepared | RunPhase::Generating)
            || !matches!(run.status, super::core::RunStatus::Running)
        {
            return Err(ReportError::new("RUN_PHASE_INVALID", "报告尚未准备好提交"));
        }
        validate_report(&run.context_json, staged.report, staged.markdown)?;
        let previous: Option<(String, String)> = tx.query_row("SELECT r.run_id,r.expected_sha256 FROM daily_reports d JOIN report_runs r ON r.run_id=d.current_run_id WHERE d.date=?", [&run.target_date], |row| Ok((row.get(0)?,row.get(1)?))).optional()?;
        tx.execute("UPDATE report_runs SET phase='db_committed',quality=?,report_json=?,markdown=?,expected_sha256=?,previous_sha256=?,previous_run_id=?,output_path=?,publication_fingerprint=?,updated_at=? WHERE run_id=?",
            params![staged.report["quality"].as_str(),frozen_report_json(staged.report)?,staged.markdown,digest(staged.markdown.as_bytes()),previous.as_ref().map(|value| &value.1),previous.as_ref().map(|value| &value.0),staged.output_path,staged.publication_fingerprint,timestamp(now),id])?;
        tx.execute("DELETE FROM report_run_sources WHERE run_id=?", [id])?;
        insert_sources(&tx, id, staged.report["sources"].as_array().unwrap())?;
        tx.commit()?;
        Ok(())
    }

    pub fn mark_published(
        &self,
        id: &str,
        verified_sha256: &str,
        now: DateTime<Utc>,
    ) -> Result<(), ReportError> {
        let mut conn = self.connection()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let run = read_run(&tx, id)?;
        if run.phase != RunPhase::DbCommitted
            || run.expected_sha256.as_deref() != Some(verified_sha256)
        {
            return Err(ReportError::new(
                "PUBLICATION_NOT_VERIFIED",
                "正文发布校验未通过",
            ));
        }
        if matches!(run.run_kind.as_str(), "weekly" | "monthly") {
            super::periods::mark_published(&tx, &run, now)?;
        } else {
            mark_daily_published(&tx, &run, now)?;
        }
        tx.execute("UPDATE report_runs SET phase='published',status='succeeded',error_code=NULL,updated_at=?,finished_at=? WHERE run_id=?", params![timestamp(now),timestamp(now),id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn finish_preview(
        &self,
        id: &str,
        report: &Value,
        markdown: &str,
        now: DateTime<Utc>,
    ) -> Result<(), ReportError> {
        let mut conn = self.connection()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let run = read_run(&tx, id)?;
        if run.run_kind != "preview" {
            return Err(ReportError::new(
                "RUN_PHASE_INVALID",
                "当前运行不是报告预览",
            ));
        }
        validate_report(&run.context_json, report, markdown)?;
        let count = tx.execute("UPDATE report_runs SET phase='preview',status='succeeded',quality=?,report_json=?,markdown=?,expected_sha256=?,updated_at=?,finished_at=? WHERE run_id=? AND status='running'", params![report["quality"].as_str(),frozen_report_json(report)?,markdown,digest(markdown.as_bytes()),timestamp(now),timestamp(now),id])?;
        changed_one(count, "RUN_PHASE_INVALID")?;
        tx.commit()?;
        Ok(())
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
        changed_one(self.connection()?.execute("UPDATE report_runs SET phase='preview',status='succeeded',quality='complete',report_json=?,updated_at=?,finished_at=? WHERE run_id=? AND run_kind='model_check' AND phase IN ('prepared','generating') AND status='running'",params![result.to_string(),timestamp(now),timestamp(now),id])?,"RUN_PHASE_INVALID")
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
) -> Result<(), ReportError> {
    let id = &run.run_id;
    if daily_pointer(tx, &run.target_date)? != run.previous_run_id {
        return Err(ReportError::new(
            "PUBLICATION_VERSION_CHANGED",
            "正式版本在发布期间改变",
        ));
    }
    let report = read_frozen_report_json(
        run.report_json
            .as_deref()
            .ok_or_else(|| ReportError::new("REPORT_NOT_STAGED", "缺少已提交正文"))?,
    )?;
    let version = report["schema_version"]
        .as_i64()
        .ok_or_else(|| ReportError::new("REPORT_SCHEMA_UNSUPPORTED", "报告格式无效"))?;
    tx.execute("INSERT INTO daily_reports(date,completed_work,work_summary,next_plan,raw_json,schema_version,report_kind,current_run_id) VALUES (?,'','','',?,?,?,?) ON CONFLICT(date) DO UPDATE SET completed_work='',work_summary='',next_plan='',raw_json=excluded.raw_json,schema_version=excluded.schema_version,report_kind=excluded.report_kind,current_run_id=excluded.current_run_id,updated_at=?",
        params![run.target_date,run.report_json,version,report["report_kind"].as_str().unwrap_or("file_evidence"),id,timestamp(now)])?;
    if run.regeneration_reason.is_some() {
        tx.execute("UPDATE report_runs SET status='cancelled',error_code='RUN_SUPERSEDED',updated_at=?,finished_at=? WHERE run_kind='report' AND scope_id=? AND target_date=? AND phase IN ('prepared','generating','db_committed') AND status!='succeeded' AND run_id!=? AND created_at<=?", params![timestamp(now),timestamp(now),run.scope_id,run.target_date,id,run.created_at])?;
    }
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
        self.create_run(context, kind, generation_id, reason, now, false)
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
        self.create_run(context, kind, generation_id, reason, now, true)
    }

    fn create_run(
        &self,
        context: &RunContext,
        kind: &str,
        generation_id: &str,
        reason: Option<&str>,
        now: DateTime<Utc>,
        personal: bool,
    ) -> Result<RunRecord, ReportError> {
        context.validate()?;
        if !["report", "preview", "model_check", "weekly", "monthly"].contains(&kind) {
            return Err(ReportError::new("RUN_KIND_INVALID", "不支持的运行类型"));
        }
        let mut conn = self.connection()?;
        let transaction = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute("INSERT INTO report_runs(run_id,scope_id,target_date,timezone,run_kind,context_json,config_fingerprint,generation_id,regeneration_reason,created_at,updated_at) VALUES (?,?,?,?,?,?,?,?,?,?,?)",
            params![context.run_id,context.scope_id,context.target_date.to_string(),context.timezone,kind,
                String::from_utf8(canonical_json(&serde_json::to_value(context)?)?).unwrap(),context.config_fingerprint,generation_id,reason,timestamp(now),timestamp(now)])?;
        if personal {
            transaction.execute(
                "INSERT INTO report_metadata(key,value) VALUES(?,?)",
                params![personal_run_key(&context.run_id), PERSONAL_RUN_MARKER],
            )?;
        }
        transaction.commit()?;
        self.get(&context.run_id)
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
        let mut conn = self.connection()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute("UPDATE report_runs SET phase='prepared',snapshot_path=?,snapshot_sha256=?,input_fingerprint=?,updated_at=? WHERE run_id=? AND phase IN ('created','scanning') AND status='running'", params![snapshot.path,snapshot.sha256,fingerprint,timestamp(now),id])?;
        changed_one(changed, "RUN_INPUT_ALREADY_FROZEN")?;
        insert_sources(&tx, id, sources)?;
        tx.commit()?;
        Ok(())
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
                    materials.snapshot_sha256.as_deref().map(|sha| relative_path(&materials.run_id, "personal-materials", sha)),
                    materials.snapshot_sha256, materials.input_fingerprint,
                    materials.generation_id, materials.config_fingerprint],
        )?;
        changed_one(changed, "RUN_INPUT_ALREADY_FROZEN")
    }

    pub fn resume(&self, id: &str, now: DateTime<Utc>) -> Result<RunRecord, ReportError> {
        let mut conn = self.connection()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute("UPDATE report_runs SET status='running',error_code=CASE WHEN error_code='OUTPUT_CONFLICT_CAPTURED' THEN error_code ELSE NULL END,finished_at=NULL,updated_at=? WHERE run_id=? AND phase IN ('prepared','generating','db_committed') AND status!='succeeded' AND COALESCE(error_code,'')!='RUN_SUPERSEDED'", params![timestamp(now),id])?;
        changed_one(changed, "RUN_NOT_RECOVERABLE")?;
        tx.execute("UPDATE report_model_calls SET status='unknown',error_code='CALL_RESULT_UNKNOWN',finished_at=? WHERE run_id=? AND status='reserved'", params![timestamp(now),id])?;
        tx.commit()?;
        self.get(id)
    }

    pub fn fail(
        &self,
        id: &str,
        code: &str,
        cancelled: bool,
        now: DateTime<Utc>,
    ) -> Result<(), ReportError> {
        self.connection()?.execute("UPDATE report_runs SET status=?,error_code=?,updated_at=?,finished_at=? WHERE run_id=? AND status!='succeeded'", params![if cancelled {"cancelled"} else {"failed"},code,timestamp(now),timestamp(now),id])?;
        Ok(())
    }

    pub fn recover_interrupted(
        &self,
        now: DateTime<Utc>,
        _lock: &ReportLock,
    ) -> Result<(), ReportError> {
        let mut conn = self.connection()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            &format!(
                "UPDATE report_model_calls SET status='unknown',error_code='CALL_RESULT_UNKNOWN',finished_at=?
                 WHERE status='reserved' AND EXISTS(SELECT 1 FROM report_metadata m WHERE m.key='{PERSONAL_RUN_PREFIX}'||report_model_calls.run_id AND m.value='{PERSONAL_RUN_MARKER}')"
            ),
            [timestamp(now)],
        )?;
        tx.execute(
            &format!(
                "UPDATE report_runs SET status='failed',error_code='RUN_INTERRUPTED',updated_at=?,finished_at=?
                 WHERE status='running' AND EXISTS(SELECT 1 FROM report_metadata m WHERE m.key='{PERSONAL_RUN_PREFIX}'||report_runs.run_id AND m.value='{PERSONAL_RUN_MARKER}') AND (phase IN ('created','scanning') OR run_kind!='report')"
            ),
            params![timestamp(now), timestamp(now)],
        )?;
        tx.commit()?;
        Ok(())
    }
}
