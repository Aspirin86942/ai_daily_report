//! Outstanding personal reports stay visible until their current publication is usable.
use crate::{
    processing_cache::RETENTION_DAYS,
    store::queries::{personal_failure_summaries, personal_recovery_candidates},
    types, ReportError,
};
use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::Connection;
use serde::{de::IgnoredAny, Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Debug, Serialize)]
pub struct Issue {
    pub target_date: NaiveDate,
    pub run_id: String,
    pub missing_summary: bool,
    pub reason_codes: Vec<String>,
    pub calls_used: u64,
    pub material_window_open: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RecoveryOmissions {
    read_failed: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RecoverySelection {
    observed_files: Option<u64>,
    omissions: Option<RecoveryOmissions>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RecoveryGap {
    code: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RecoveryReport {
    schema_version: Option<u64>,
    quality: Option<String>,
    items: Option<Vec<IgnoredAny>>,
    gaps: Option<Vec<RecoveryGap>>,
    selection: Option<RecoverySelection>,
    user_notes: Option<String>,
}

impl RecoveryReport {
    fn reasons(&self) -> Vec<String> {
        let selection = self.selection.as_ref();
        let read_failed = selection
            .and_then(|s| s.omissions.as_ref())
            .and_then(|o| o.read_failed)
            .unwrap_or(0);
        let observed_files = selection.and_then(|s| s.observed_files).unwrap_or(0);
        collect_reasons(
            self.schema_version,
            self.gaps
                .iter()
                .flatten()
                .filter_map(|gap| gap.code.as_deref()),
            read_failed,
            self.items.as_ref().is_some_and(Vec::is_empty),
            observed_files,
            self.user_notes.as_deref().unwrap_or(""),
        )
    }
}

fn is_attention_gap(code: &str) -> bool {
    (code.starts_with("MODEL_") && code != "MODEL_COMPACTION_TOO_LONG")
        || matches!(
            code,
            "PERSONAL_SUMMARY_UNAVAILABLE"
                | "PERSONAL_CALL_LIMIT"
                | "PARSE_UNAVAILABLE"
                | "OFFICE_CONTENT_MISSING"
                | "ARCHIVE_INPUT_PENDING"
                | "MEMORY_RESERVE"
                | "PROCESSING_CACHE_FULL"
                | "PROCESSING_DEADLINE"
                | "RUN_BUDGET_DEFERRED"
        )
}

fn collect_reasons<'a>(
    schema_version: Option<u64>,
    gaps: impl Iterator<Item = &'a str>,
    read_failed: u64,
    items_empty: bool,
    observed_files: u64,
    user_notes: &str,
) -> Vec<String> {
    if !matches!(schema_version, Some(5 | 6)) {
        return vec![];
    }
    let mut reasons = BTreeSet::new();
    for code in gaps {
        if is_attention_gap(code) {
            reasons.insert(code.to_owned());
        }
    }
    if read_failed > 0 {
        reasons.insert("PARSE_UNAVAILABLE".into());
    }
    if items_empty && (observed_files > 0 || !user_notes.is_empty()) {
        reasons.insert("PERSONAL_SUMMARY_UNAVAILABLE".into());
    }
    reasons.into_iter().collect()
}

pub fn reasons(report: &Value) -> Vec<String> {
    collect_reasons(
        report["schema_version"].as_u64(),
        report["gaps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|gap| gap["code"].as_str()),
        report["selection"]["omissions"]["read_failed"]
            .as_u64()
            .unwrap_or(0),
        report["items"].as_array().is_some_and(Vec::is_empty),
        report["selection"]["observed_files"].as_u64().unwrap_or(0),
        report["user_notes"].as_str().unwrap_or(""),
    )
}

pub fn issues(
    conn: &Connection,
    scope: &str,
    now: DateTime<Utc>,
) -> Result<Vec<Issue>, ReportError> {
    let today = now.with_timezone(&types::shanghai()).date_naive();
    let rows = personal_recovery_candidates(conn, scope)?;
    let mut result = Vec::new();
    for row in rows {
        let target_date = types::parse_date(&row.target_date)
            .map_err(|_| ReportError::new("PERSONAL_RECOVERY_INVALID", "历史日报日期无效"))?;
        let report = row
            .report_json
            .as_deref()
            .map(serde_json::from_str::<RecoveryReport>)
            .transpose()?;
        let (reason_codes, missing_summary) = if let Some(report) = &report {
            (
                report.reasons(),
                report.items.as_ref().is_some_and(Vec::is_empty)
                    && report.quality.as_deref() != Some("no_changes"),
            )
        } else {
            (
                vec![row
                    .error_code
                    .unwrap_or_else(|| "REPORT_NOT_PUBLISHED".into())],
                true,
            )
        };
        if reason_codes.is_empty() {
            continue;
        }
        let calls_used = match row.calls_budget_json {
            Some(text) => serde_json::from_str::<Value>(&text)?["used"]
                .as_u64()
                .ok_or_else(|| {
                    ReportError::new("PERSONAL_CALL_RECORD_INVALID", "历史调用计数无效")
                })?,
            None => 0,
        };
        result.push(Issue {
            target_date,
            run_id: row.run_id,
            missing_summary,
            reason_codes,
            calls_used,
            material_window_open: target_date < today
                && target_date >= today - chrono::Duration::days(RETENTION_DAYS),
        });
    }
    // Detailed failed runs expire; their compact daily summary must retain the alert.
    for row in personal_failure_summaries(conn, scope)? {
        let summary: Value = serde_json::from_str(&row)?;
        let date = types::parse_date(summary["target_date"].as_str().unwrap_or(""))
            .map_err(|_| ReportError::new("PERSONAL_RECOVERY_INVALID", "历史日报摘要日期无效"))?;
        if result.iter().any(|issue| issue.target_date == date) {
            continue;
        }
        result.push(Issue {
            target_date: date,
            run_id: summary["last_failure"]["run_id"]
                .as_str()
                .unwrap_or("")
                .into(),
            missing_summary: true,
            reason_codes: vec![summary["last_failure"]["error_code"]
                .as_str()
                .unwrap_or("REPORT_NOT_PUBLISHED")
                .into()],
            calls_used: summary["calls"].as_u64().unwrap_or(0),
            material_window_open: false,
        });
    }
    result.sort_by_key(|issue| issue.target_date);
    Ok(result)
}
