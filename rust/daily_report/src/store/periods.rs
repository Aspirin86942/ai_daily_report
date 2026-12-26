use super::core::{metadata, timestamp, RunRecord, Store, CURRENT_PERIOD_PREFIX, REPORT_TABLES};
use super::queries::{daily_pointer, read_run};
use crate::{infra::json::read_frozen_report_json, reports::period, types::RunPhase, ReportError};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::Value;

fn table(kind: &str) -> Result<(&'static str, &'static str), ReportError> {
    REPORT_TABLES
        .iter()
        .find(|report| report.kind != "daily" && report.kind == kind)
        .map(|report| (report.name, report.key))
        .ok_or_else(|| ReportError::new("RUN_KIND_INVALID", "周月报类型无效"))
}
fn key(kind: &str, label: &str) -> String {
    format!("{CURRENT_PERIOD_PREFIX}{kind}:{label}")
}
fn current(conn: &Connection, kind: &str, label: &str) -> Result<Option<RunRecord>, ReportError> {
    let (table, column) = table(kind)?;
    let Some(id) = metadata(conn, &key(kind, label))? else {
        return Ok(None);
    };
    let run = read_run(conn, &id)?;
    let raw: Option<String> = conn
        .query_row(
            &format!("SELECT raw_json FROM {table} WHERE {column}=?"),
            [label],
            |row| row.get(0),
        )
        .optional()?;
    if run.run_kind != kind || run.phase != RunPhase::Published || run.report_json != raw {
        return Err(ReportError::new(
            "PUBLICATION_VERSION_CHANGED",
            "周月报数据库正文与正式版本不一致",
        ));
    }
    Ok(Some(run))
}

impl Store {
    pub fn current_period(
        &self,
        kind: &str,
        label: &str,
    ) -> Result<Option<RunRecord>, ReportError> {
        current(&self.connection()?, kind, label)
    }
    pub(crate) fn publication_pointer(
        &self,
        run: &RunRecord,
        period_label: Option<&str>,
    ) -> Result<Option<String>, ReportError> {
        let connection = self.connection()?;
        match period_label {
            Some(label) => Ok(current(&connection, &run.run_kind, label)?.map(|run| run.run_id)),
            None => daily_pointer(&connection, &run.target_date),
        }
    }
}

pub(crate) struct StoredPeriod<'a> {
    pub label: String,
    run: &'a RunRecord,
    raw: &'a str,
    report: Value,
}

impl RunRecord {
    // 写文件前和事务内各自解码当时的运行记录，不能沿用另一次读取的校验结果。
    pub(crate) fn stored_period(&self) -> Result<Option<StoredPeriod<'_>>, ReportError> {
        if !matches!(self.run_kind.as_str(), "weekly" | "monthly") {
            return Ok(None);
        }
        let raw = self
            .report_json
            .as_deref()
            .ok_or_else(|| ReportError::new("REPORT_NOT_STAGED", "周月报正文缺失"))?;
        let report = read_frozen_report_json(raw)?;
        let label = period::validate_identity(&self.run_kind, &report)?;
        Ok(Some(StoredPeriod {
            label,
            run: self,
            raw,
            report,
        }))
    }
}

impl StoredPeriod<'_> {
    pub(super) fn mark_published(
        self,
        tx: &Transaction<'_>,
        now: DateTime<Utc>,
    ) -> Result<(), ReportError> {
        let Self {
            label,
            run,
            raw,
            report,
        } = self;
        let id = &run.run_id;
        if current(tx, &run.run_kind, &label)?.map(|r| r.run_id) != run.previous_run_id {
            return Err(ReportError::new(
                "PUBLICATION_VERSION_CHANGED",
                "正式周月报版本已经改变",
            ));
        }
        let (table, column) = table(&run.run_kind)?;
        let fields: Vec<_> = period::fields(&run.run_kind)?
            .iter()
            .map(|&(name, _)| name)
            .collect();
        let mut columns = fields.join(",");
        columns.push_str(",raw_json,updated_at");
        let marks = vec!["?"; fields.len() + 2].join(",");
        let updates = columns
            .split(',')
            .filter(|name| *name != column)
            .map(|name| format!("{name}=excluded.{name}"))
            .collect::<Vec<_>>()
            .join(",");
        // 直接绑定已验证的字段和原 JSON，避免重新编码或复制整份历史正文。
        let updated_at = timestamp(now);
        let values = fields
            .iter()
            .map(|name| report[*name].as_str().expect("validated period text"))
            .chain([raw, updated_at.as_str()]);
        tx.execute(
            &format!(
                "INSERT INTO {table}({columns}) VALUES ({marks})
                 ON CONFLICT({column}) DO UPDATE SET {updates}"
            ),
            rusqlite::params_from_iter(values),
        )?;
        tx.execute(
            "INSERT INTO report_metadata(key,value) VALUES (?,?)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key(&run.run_kind, &label), id],
        )?;
        Ok(())
    }
}
