#[path = "support/command.rs"]
mod command;
use serde_json::Value;
use std::{fs, path::Path, process::Output};

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("config")).unwrap();
    fs::create_dir(root.join("work")).unwrap();
    let settings = serde_json::json!({
        "paths": {
            "work_dir": root.join("work"),
            "data_dir": root.join("data"),
            "db_dir": root.join("db"),
            "reports_dir": root.join("reports"),
            "log_dir": root.join("logs")
        }
    });
    fs::write(root.join("config/settings.yaml"), settings.to_string()).unwrap();
    dir
}

fn run_cli(root: &Path, args: &[&str]) -> Output {
    command::isolated(env!("CARGO_BIN_EXE_ai-daily-report"), root)
        .arg("--config-dir")
        .arg(root.join("config"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn cli_dry_run_list_and_runs_use_isolated_config_without_model_credentials() {
    let dir = fixture();
    let call = |args: &[&str]| {
        let output = run_cli(dir.path(), args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    assert_eq!(
        call(&["daily", "--target-date", "2026-10-11", "--dry-run"])["action"],
        "dry_run"
    );
    call(&["runs", "--target-date", "2026-10-11"]);
    call(&["list"]);
    assert!(!dir.path().join("reports/daily/2026-10-11.md").exists());
}

#[test]
fn health_command_reports_unhealthy_config_without_credentials() {
    let dir = fixture();
    let output = run_cli(dir.path(), &["health", "--format", "text"]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "缺少报告库时应返回 unhealthy"
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("unhealthy"));
}

#[test]
fn scheduled_log_write_failure_exits_3_for_health_and_completed_daily_but_preserves_daily_errors() {
    let dir = fixture();
    let logs = dir.path().join("logs");

    // Block `logs/personal` with a regular file so `append_scheduled_log` fails after report work.
    fs::create_dir_all(&logs).unwrap();
    let blocked = logs.join("personal");
    fs::write(&blocked, "block personal log directory").unwrap();

    // 1) health --scheduled --output <file>: report stays intact on disk & stdout, exits 3.
    let health_out = dir.path().join("health-explicit.json");
    let health = run_cli(
        dir.path(),
        &[
            "health",
            "--scheduled",
            "--output",
            health_out.to_str().unwrap(),
        ],
    );
    assert_eq!(health.status.code(), Some(3));
    assert!(health_out.is_file());
    let health_json: Value = serde_json::from_slice(&fs::read(&health_out).unwrap()).unwrap();
    assert_eq!(health_json["status"], "unhealthy");
    let health_err: Value = serde_json::from_slice(&health.stderr).unwrap();
    assert_eq!(health_err["phase"], "scheduled_log");

    // 2) daily --scheduled succeeds with `no_changes` (0 LLM calls), prints JSON with scheduled_log_error, exits 3.
    let daily_ok = run_cli(dir.path(), &["daily", "--scheduled"]);
    assert_eq!(daily_ok.status.code(), Some(3));
    let daily_json: Value = serde_json::from_slice(&daily_ok.stdout).unwrap();
    assert_eq!(daily_json["action"], "published");
    assert_eq!(daily_json["model_calls"], 0);
    assert!(daily_json["scheduled_log_error"]["error_code"].is_string());
    let daily_log_err: Value = serde_json::from_slice(&daily_ok.stderr).unwrap();
    assert_eq!(daily_log_err["phase"], "scheduled_log");
    let mut expected = daily_json["scheduled_log_error"].clone();
    assert_eq!(expected.as_object().unwrap().len(), 3);
    assert!(expected["message"].is_string());
    assert!(expected["retryable"].is_boolean());
    expected["phase"] = "scheduled_log".into();
    assert_eq!(daily_log_err, expected);

    // 3) daily --scheduled fails cleanly in business execution: preserves exit code 1 & original error code.
    fs::remove_dir_all(dir.path().join("data")).unwrap();
    fs::remove_dir_all(dir.path().join("db")).unwrap();
    fs::remove_dir_all(dir.path().join("work")).unwrap();
    let daily_fail = run_cli(dir.path(), &["daily", "--scheduled"]);
    assert_eq!(daily_fail.status.code(), Some(1));
    assert!(daily_fail.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&daily_fail.stderr);
    let lines: Vec<Value> = stderr
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["phase"], "scheduled_log");
    assert!(lines[1]["phase"].is_null());
    assert!(lines[1]["error_code"].is_string());
    assert_ne!(lines[1]["error_code"], lines[0]["error_code"]);
}
