use crate::{types::Period, ReportError};
use serde_json::Value;

type PeriodField = (&'static str, Option<&'static str>);

pub(crate) fn fields(kind: &str) -> Result<&'static [PeriodField], ReportError> {
    match kind {
        "weekly" => Ok(&[
            ("week_label", None),
            ("date_range", None),
            ("completed_work", Some("完成工作")),
            ("self_growth", Some("自我成长")),
            ("improvement_actions", Some("改进行动")),
            ("work_summary", Some("工作总结")),
            ("next_plan", Some("下步计划")),
            ("support_needed", Some("所需支持")),
            ("other_notes", Some("其他事项")),
        ]),
        "monthly" => Ok(&[
            ("year_month", None),
            ("overview", Some("概览")),
            ("completed_work", Some("完成工作")),
            ("work_summary", Some("工作总结")),
            ("next_plan", Some("下步计划")),
        ]),
        _ => Err(ReportError::invalid_model_response()),
    }
}

pub fn validate_identity(kind: &str, value: &Value) -> Result<String, ReportError> {
    let fields = fields(kind)?;
    let object = value
        .as_object()
        .ok_or_else(ReportError::invalid_model_response)?;
    if object.len() != fields.len()
        || fields.iter().any(|&(field, _)| {
            object
                .get(field)
                .and_then(Value::as_str)
                .is_none_or(|s| s.chars().count() > 20_000)
        })
    {
        return Err(ReportError::invalid_model_response());
    }
    let label = value[fields[0].0]
        .as_str()
        .ok_or_else(ReportError::invalid_model_response)?;
    let period = if kind == "weekly" {
        let week = Period::weekly(label)?;
        if value["date_range"] != format!("{} ~ {}", week.start, week.end) {
            return Err(ReportError::invalid_model_response());
        }
        week
    } else {
        Period::monthly(label)?
    };
    Ok(period.label)
}
