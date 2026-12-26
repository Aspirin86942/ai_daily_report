//! Outstanding personal reports stay visible until their current publication is usable.
use crate::{
    processing_cache::RETENTION_DAYS,
    reports::personal::omission,
    store::queries::{
        parse_personal_calls_used, parse_utc, personal_failure_summaries,
        visit_personal_recovery_candidates,
    },
    types, ReportError,
};
use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::Connection;
use serde::{de::IgnoredAny, Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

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

// Stored JSON is streamed strictly. The Value API historically ignores individual
// ill-typed fields and gaps while keeping attention reasons from the other fields.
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
        if !matches!(self.schema_version, Some(5 | 6)) {
            return vec![];
        }
        let mut reasons: BTreeSet<_> = self
            .gaps
            .iter()
            .flatten()
            .filter_map(|gap| gap.code.as_deref())
            .filter(|code| is_attention_gap(code))
            .map(str::to_owned)
            .collect();
        let selection = self.selection.as_ref();
        if selection
            .and_then(|s| s.omissions.as_ref())
            .and_then(|o| o.read_failed)
            .unwrap_or(0)
            > 0
        {
            reasons.insert("PARSE_UNAVAILABLE".into());
        }
        if self.items.as_ref().is_some_and(Vec::is_empty)
            && (selection.and_then(|s| s.observed_files).unwrap_or(0) > 0
                || self.user_notes.as_deref().is_some_and(|s| !s.is_empty()))
        {
            reasons.insert("PERSONAL_SUMMARY_UNAVAILABLE".into());
        }
        reasons.into_iter().collect()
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

pub fn reasons(report: &Value) -> Vec<String> {
    let selection = &report["selection"];
    let gaps = report["gaps"].as_array().map(|items| {
        items
            .iter()
            .filter(|gap| gap.is_object())
            .filter_map(|gap| RecoveryGap::deserialize(gap).ok())
            .collect()
    });
    RecoveryReport {
        schema_version: report["schema_version"].as_u64(),
        quality: report["quality"].as_str().map(str::to_owned),
        items: Vec::deserialize(&report["items"]).ok(),
        gaps,
        selection: Some(RecoverySelection {
            observed_files: selection["observed_files"].as_u64(),
            omissions: Some(RecoveryOmissions {
                read_failed: selection["omissions"][omission::READ_FAILED].as_u64(),
            }),
        }),
        user_notes: report["user_notes"].as_str().map(str::to_owned),
    }
    .reasons()
}

pub fn issues(
    conn: &Connection,
    scope: &str,
    now: DateTime<Utc>,
) -> Result<Vec<Issue>, ReportError> {
    let _snapshot = conn
        .is_autocommit()
        .then(|| conn.unchecked_transaction())
        .transpose()?;
    let today = now.with_timezone(&types::shanghai()).date_naive();
    let mut result = BTreeMap::new();
    for summary in personal_failure_summaries(conn, scope)? {
        let date = types::parse_date(summary["target_date"].as_str().unwrap_or(""))
            .map_err(|_| ReportError::new("PERSONAL_RECOVERY_INVALID", "历史日报摘要日期无效"))?;
        let failure = &summary["last_failure"];
        let time = summary["last_failure_at"].as_str().and_then(parse_utc);
        let issue = Issue {
            target_date: date,
            run_id: failure["run_id"].as_str().unwrap_or_default().into(),
            missing_summary: true,
            reason_codes: vec![failure["error_code"]
                .as_str()
                .unwrap_or("REPORT_NOT_PUBLISHED")
                .into()],
            calls_used: summary["calls"].as_u64().unwrap_or(0),
            material_window_open: false,
        };
        result.insert(date, (time, issue));
    }
    visit_personal_recovery_candidates(conn, scope, |row| {
        let target_date = types::parse_date(&row.target_date)
            .map_err(|_| ReportError::new("PERSONAL_RECOVERY_INVALID", "历史日报日期无效"))?;
        if result.get(&target_date).is_some_and(|(time, prior)| {
            row.retrying || (*time, &prior.run_id) > (row.created_at, &row.run_id)
        }) {
            return Ok(());
        }
        let report = row
            .report_json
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
            if row.published {
                result.remove(&target_date);
            }
            return Ok(());
        }
        let calls_used =
            parse_personal_calls_used(row.calls_budget_json.as_deref(), "历史调用计数无效")?;
        let issue = Issue {
            target_date,
            run_id: row.run_id,
            missing_summary,
            reason_codes,
            calls_used,
            material_window_open: target_date < today
                && target_date >= today - chrono::Duration::days(RETENTION_DAYS),
        };
        result.insert(target_date, (row.created_at, issue));
        Ok(())
    })?;
    Ok(result.into_values().map(|(_, issue)| issue).collect())
}

#[cfg(test)]
mod tests {
    use super::{reasons, RecoveryReport};
    use serde_json::json;

    #[test]
    fn saved_projection_preserves_optional_fields_and_rejects_wrong_types() {
        for raw in [
            r#"{}"#,
            r#"[]"#,
            r#"{"selection":[]}"#,
            r#"{"gaps":[{},[]]}"#,
        ] {
            let report: RecoveryReport = serde_json::from_str(raw).unwrap();
            assert!(report.reasons().is_empty());
        }
        for raw in [
            r#"{"selection":1}"#,
            r#"{"items":"invalid"}"#,
            r#"{"gaps":[null]}"#,
        ] {
            assert!(serde_json::from_str::<RecoveryReport>(raw).is_err());
        }
    }

    #[test]
    fn value_reasons_tolerate_individual_invalid_fields_but_stored_reports_are_strict() {
        let report = json!({
            "schema_version": 6, "items": [], "quality": false, "user_notes": 12,
            "selection": {"observed_files": 1, "omissions": {"read_failed": "invalid"}},
            "gaps": [null, ["MODEL_FALSE"], {"code":"MODEL_TIMEOUT"}, {"code":7}]
        });
        assert_eq!(
            reasons(&report),
            ["MODEL_TIMEOUT", "PERSONAL_SUMMARY_UNAVAILABLE"]
        );
        assert!(serde_json::from_str::<RecoveryReport>(&report.to_string()).is_err());
        assert_eq!(
            reasons(&json!({"schema_version":5, "selection":{"omissions":{"read_failed":1}}})),
            ["PARSE_UNAVAILABLE"]
        );
        assert!(reasons(&json!({"schema_version":6, "items":[], "selection":[1]})).is_empty());
    }
}
