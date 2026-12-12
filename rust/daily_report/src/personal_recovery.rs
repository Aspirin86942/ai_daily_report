//! Outstanding personal reports stay visible until their current publication is usable.
use crate::{
    processing_cache::RETENTION_DAYS,
    store::queries::{
        parse_personal_calls_used, personal_failure_summaries, visit_personal_recovery_candidates,
    },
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
struct RecoverySelection<const LENIENT: bool> {
    #[serde(default, deserialize_with = "projected::<_, _, LENIENT>")]
    observed_files: Option<u64>,
    #[serde(default, deserialize_with = "projected_object::<_, _, LENIENT>")]
    omissions: Option<RecoveryOmissions>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RecoveryGap {
    code: Option<String>,
}

// Stored JSON is streamed strictly. The Value API historically ignores individual
// ill-typed fields and gaps while keeping attention reasons from the other fields.
fn projected<
    'de,
    T: Deserialize<'de> + Default,
    D: serde::Deserializer<'de>,
    const LENIENT: bool,
>(
    d: D,
) -> Result<T, D::Error> {
    let result = T::deserialize(d);
    if LENIENT {
        Ok(result.unwrap_or_default())
    } else {
        result
    }
}

fn projected_object<'de, T, D, const LENIENT: bool>(d: D) -> Result<T, D::Error>
where
    T: serde::de::DeserializeOwned + Default,
    D: serde::Deserializer<'de>,
{
    if !LENIENT {
        return T::deserialize(d);
    }
    let value = Value::deserialize(d)?;
    Ok(if value.is_object() {
        T::deserialize(value).unwrap_or_default()
    } else {
        T::default()
    })
}

#[derive(Deserialize)]
#[serde(transparent)]
struct Gap<const LENIENT: bool>(
    #[serde(deserialize_with = "projected_object::<_, _, LENIENT>")] RecoveryGap,
);

#[derive(Default, Deserialize)]
struct RecoveryReport<const LENIENT: bool = false> {
    #[serde(default, deserialize_with = "projected::<_, _, LENIENT>")]
    schema_version: Option<u64>,
    #[serde(default, deserialize_with = "projected::<_, _, LENIENT>")]
    quality: Option<String>,
    #[serde(default, deserialize_with = "projected::<_, _, LENIENT>")]
    items: Option<Vec<IgnoredAny>>,
    #[serde(default, deserialize_with = "projected::<_, _, LENIENT>")]
    gaps: Option<Vec<Gap<LENIENT>>>,
    #[serde(default, deserialize_with = "projected_object::<_, _, LENIENT>")]
    selection: Option<RecoverySelection<LENIENT>>,
    #[serde(default, deserialize_with = "projected::<_, _, LENIENT>")]
    user_notes: Option<String>,
}

impl<const LENIENT: bool> RecoveryReport<LENIENT> {
    fn reasons(&self) -> Vec<String> {
        if !matches!(self.schema_version, Some(5 | 6)) {
            return vec![];
        }
        let mut reasons: BTreeSet<_> = self
            .gaps
            .iter()
            .flatten()
            .filter_map(|gap| gap.0.code.as_deref())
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
    if !report.is_object() {
        return Vec::new();
    }
    RecoveryReport::<true>::deserialize(report)
        .unwrap_or_default()
        .reasons()
}

pub fn issues(
    conn: &Connection,
    scope: &str,
    now: DateTime<Utc>,
) -> Result<Vec<Issue>, ReportError> {
    let today = now.with_timezone(&types::shanghai()).date_naive();
    let mut result = Vec::new();
    visit_personal_recovery_candidates(conn, scope, |row| {
        let target_date = types::parse_date(&row.target_date)
            .map_err(|_| ReportError::new("PERSONAL_RECOVERY_INVALID", "历史日报日期无效"))?;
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
            return Ok(());
        }
        let calls_used =
            parse_personal_calls_used(row.calls_budget_json.as_deref(), "历史调用计数无效")?;
        result.push(Issue {
            target_date,
            run_id: row.run_id,
            missing_summary,
            reason_codes,
            calls_used,
            material_window_open: target_date < today
                && target_date >= today - chrono::Duration::days(RETENTION_DAYS),
        });
        Ok(())
    })?;
    // Detailed failed runs expire; their compact daily summary must retain the alert.
    let mut dates: BTreeSet<_> = result.iter().map(|issue| issue.target_date).collect();
    for row in personal_failure_summaries(conn, scope)? {
        let summary: Value = serde_json::from_str(&row)?;
        let date = types::parse_date(summary["target_date"].as_str().unwrap_or(""))
            .map_err(|_| ReportError::new("PERSONAL_RECOVERY_INVALID", "历史日报摘要日期无效"))?;
        if !dates.insert(date) {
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
    result.sort_unstable_by(|left, right| {
        (left.target_date, &left.run_id).cmp(&(right.target_date, &right.run_id))
    });
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::{reasons, RecoveryReport};
    use serde_json::json;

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
