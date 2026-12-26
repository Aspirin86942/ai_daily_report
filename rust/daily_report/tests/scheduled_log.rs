use ai_daily_report::{
    config::AppConfig, operations::append_scheduled_log, store::Store, ReportError,
};
use chrono::{DateTime, Utc};
use serde_json::json;
use std::{collections::BTreeMap, fs, time::Instant};

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-10-17T01:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

#[test]
fn retryable_errors_keep_their_cli_and_scheduler_contract() {
    for code in [
        "REPORT_ALREADY_RUNNING",
        "IO_FAILED",
        "PROCESSING_READ_FAILED",
        "MAGPIE_UNAVAILABLE",
    ] {
        let error = ReportError::new(code, "失败");
        assert_eq!(
            error.as_json(),
            json!({"error_code": code, "message": "失败", "retryable": true})
        );
    }
    for code in [
        "MODEL_TIMEOUT_OTHER",
        "MODEL_CALL_RESULT_UNKNOWN",
        "MAGPIE_INVALID",
        "PROCESSING_CACHE_FULL",
        "OTHER",
    ] {
        assert!(!ReportError::new(code, "").retryable(), "{code}");
    }
    let io = ReportError::from(std::io::Error::other("读取失败"));
    assert_eq!(io.code, "IO_FAILED");
    assert!(io.retryable());
}

#[test]
fn transport_failures_retain_their_specific_code_and_retry_policy() {
    use ai_daily_report::model::transport::TransportFailure;

    for (failure, expected, retryable) in [
        (
            TransportFailure::Connection,
            "MODEL_CONNECTION_FAILED",
            true,
        ),
        (
            TransportFailure::ConnectTimeout,
            "MODEL_CONNECT_TIMEOUT",
            true,
        ),
        (
            TransportFailure::Interrupted,
            "MODEL_RESPONSE_INTERRUPTED",
            true,
        ),
        (TransportFailure::Timeout, "MODEL_TIMEOUT", true),
        (
            TransportFailure::InvalidResponse,
            "MODEL_RESPONSE_TOO_LARGE",
            false,
        ),
        (
            TransportFailure::Configuration,
            "MODEL_TRANSPORT_INVALID",
            false,
        ),
        (
            TransportFailure::PermissionDenied,
            "ARCHIVE_MODEL_PERMISSION_DENIED",
            false,
        ),
    ] {
        assert_eq!(
            ReportError::new(failure.code(), "失败").as_json(),
            json!({"error_code": expected, "message": "失败", "retryable": retryable}),
            "{failure:?}"
        );
    }
}

#[test]
fn invalid_personal_and_historical_model_responses_return_the_same_public_error() {
    use ai_daily_report::{model, reports::period};

    for error in [
        model::invalid_response(),
        period::validate_identity("weekly", &json!({})).unwrap_err(),
        period::validate_identity("monthly", &json!(null)).unwrap_err(),
    ] {
        assert_eq!(
            error.as_json(),
            json!({
                "error_code": "MODEL_RESPONSE_INVALID",
                "message": "模型响应结构、内容范围或引用无效",
                "retryable": false
            })
        );
    }
}

#[test]
fn scheduled_log_records_kind_run_date_phase_and_duration() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("config")).unwrap();
    fs::create_dir_all(dir.path().join("data/db")).unwrap();
    fs::write(
        dir.path().join("config/settings.yaml"),
        "paths:\n  work_dir: work\n  data_dir: data\n  reports_dir: data/reports\n  db_dir: data/db\n  log_dir: logs\n",
    )
    .unwrap();
    let config = AppConfig::load_with_env(dir.path(), None, &BTreeMap::new()).unwrap();
    let store = Store::open(&dir.path().join("data/db/reports.sqlite3"), now()).unwrap();
    let context: ai_daily_report::types::RunContext =
        serde_json::from_str(include_str!("fixtures/context-v2.json")).unwrap();
    let generation = "a".repeat(32);
    store
        .create(&context, "report", &generation, None, now())
        .unwrap();
    let started = Instant::now();
    let ok = Ok(
        json!({"run_id":context.run_id,"target_date":"2026-10-16","action":"generated","quality":"partial","model_calls":1,"new_model_calls":0}),
    );
    append_scheduled_log(
        &config,
        "daily",
        started.elapsed().as_millis() as u64,
        Some(&context.run_id),
        Some("2026-10-16"),
        &ok,
    )
    .unwrap();
    let failed = Err(ReportError::new("MODEL_RESPONSE_INVALID", "无效响应"));
    append_scheduled_log(
        &config,
        "daily",
        5,
        Some(&context.run_id),
        Some("2026-10-16"),
        &failed,
    )
    .unwrap();
    // 调度日志按运行时刻的上海日期命名；跨午夜时读取目录内全部日志再按 run_id 筛选。
    let mut events = Vec::new();
    for entry in fs::read_dir(dir.path().join("logs/personal")).unwrap() {
        let path = entry.unwrap().path();
        if !path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("scheduled-")
        {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        for line in text.lines() {
            events.push(serde_json::from_str::<serde_json::Value>(line).unwrap());
        }
    }
    let success = events
        .iter()
        .find(|event| event["run_id"] == context.run_id && event["status"] == "succeeded")
        .expect("缺少成功调度日志");
    assert_eq!(success["kind"], "daily");
    assert_eq!(success["target_date"], "2026-10-16");
    assert_eq!(success["model_calls"], 1);
    assert_eq!(success["new_model_calls"], 0);
    assert!(success["duration_ms"].as_u64().is_some());
    let failed = events
        .iter()
        .find(|event| event["run_id"] == context.run_id && event["status"] == "failed")
        .expect("缺少失败调度日志");
    assert_eq!(failed["error_code"], "MODEL_RESPONSE_INVALID");
    assert_eq!(failed["phase"], "created", "失败记录应带运行阶段");
}
