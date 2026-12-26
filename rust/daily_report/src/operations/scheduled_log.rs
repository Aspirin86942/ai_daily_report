use crate::{
    config::AppConfig,
    infra::{fs::reject_redirects, sqlite::open_read_only},
    store::queries::run_phase as query_run_phase,
    types, ReportError,
};
use chrono::Utc;
use serde_json::{json, Value};
use std::{fs, io::Write, time::Duration};

fn run_phase(config: &AppConfig, run_id: &str) -> String {
    let path = config.reports_db_path();
    let Ok(connection) = open_read_only(
        &path,
        Duration::from_secs(1),
        "DATABASE_PATH_REDIRECTED",
        "DATABASE_MISSING",
    ) else {
        return "unknown".into();
    };
    query_run_phase(&connection, run_id)
}

fn completed_event(value: &Value, run_id: Option<&str>, target_date: Option<&str>) -> Value {
    let action = value["action"].as_str().unwrap_or("");
    let skipped = action == "skipped";
    let status = |key| {
        if skipped {
            "skipped"
        } else {
            value[key].as_str().unwrap_or("succeeded")
        }
    };
    let material = value["material_status"]
        .as_str()
        .or(value["quality"].as_str())
        .unwrap_or("unknown");
    let reasons = value.get("reason_codes").cloned().unwrap_or_else(|| {
        json!(value["checks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|check| check["level"] != "ok")
            .filter_map(|check| check["code"].as_str())
            .collect::<Vec<_>>())
    });
    let field_or = |key, fallback| {
        value
            .get(key)
            .filter(|value| !value.is_null())
            .cloned()
            .unwrap_or_else(|| json!(fallback))
    };
    let date = field_or("target_date", target_date);
    let mut event = json!({
        "status": status("status"),
        "execution_status": status("execution_status"),
        "material_status": material,
        "run_id": field_or("run_id", run_id),
        "date": date,
        "target_date": date,
        "action": value["action"],
        "quality": value["quality"],
        "errors": value["errors"],
        "reason_codes": reasons,
        "phase": "completed",
    });
    if skipped {
        event["reason"] = value["reason"].clone();
        event["model_calls"] = json!(0);
    }
    for key in ["model_calls", "new_model_calls"] {
        if let Some(calls) = value.get(key) {
            event[key] = calls.clone();
        }
    }
    event
}

pub fn append_scheduled_log(
    config: &AppConfig,
    kind: &str,
    duration_ms: u64,
    run_id: Option<&str>,
    target_date: Option<&str>,
    result: &Result<Value, ReportError>,
) -> Result<(), ReportError> {
    fs::create_dir_all(&config.paths.log_dir)?;
    let now = Utc::now();
    let local_day = now.with_timezone(&types::shanghai()).date_naive();
    let path = config
        .paths
        .log_dir
        .join(super::personal_log::file_name(local_day));
    reject_redirects(&path, "LOG_PATH_REDIRECTED")?;
    let mut event = match result {
        Ok(value) => completed_event(value, run_id, target_date),
        Err(error) => {
            let mut event = error.as_json();
            event["status"] = "failed".into();
            event["execution_status"] = "failed".into();
            event["material_status"] = "unknown".into();
            event["errors"] = 1.into();
            event["reason_codes"] = json!([error.code]);
            event["run_id"] = json!(run_id);
            event["target_date"] = json!(target_date);
            event["phase"] = run_id
                .map(|id| run_phase(config, id))
                .unwrap_or_else(|| "unknown".into())
                .into();
            event
        }
    };
    event["publication_status"] = match (kind, result) {
        ("daily", Err(_)) => "unknown",
        ("daily", Ok(value)) => match value["action"].as_str() {
            Some("published" | "existing" | "reused" | "generated" | "repaired") => "published",
            _ => "not_published",
        },
        _ => "not_applicable",
    }
    .into();
    event["at"] = json!(now);
    event["kind"] = json!(kind);
    event["duration_ms"] = json!(duration_ms);
    event["termination"] = json!("application_exit");
    if config.personal_scan() {
        return super::personal_log::append(&config.paths.log_dir, local_day, event);
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(file, "{event}")?;
    file.sync_all()?;
    Ok(())
}
