#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
use ai_daily_report::{
    cli::{Cli, Command, DailyArgs, HealthArgs, TaskCommand},
    config::AppConfig,
    health,
    operations::{self, append_scheduled_log, rollback},
    run::{personal::LogContext, repair_output, App},
    types::new_run_id,
    ReportError,
};
use chrono::{DateTime, Utc};
use clap::{CommandFactory, Parser};
use serde_json::{json, Value};
use std::{path::Path, time::Instant};

const SCHEDULED_LOG_FAILURE_EXIT_CODE: i32 = 3;

fn error_json(error: &ReportError) -> Value {
    json!({"error_code": error.code, "message": error.message, "retryable": error.retryable()})
}

fn scheduled_exit(
    status: Result<i32, ReportError>,
    log: Result<(), ReportError>,
) -> Result<i32, ReportError> {
    if let Err(error) = log {
        let mut body = error_json(&error);
        body["phase"] = json!("scheduled_log");
        eprintln!("{body}");
        return status.map(|_| SCHEDULED_LOG_FAILURE_EXIT_CODE);
    }
    status
}

fn main() {
    #[cfg(delay_network_imports)]
    {
        use windows_sys::Win32::System::LibraryLoader::{
            SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32,
        };
        // All delayed imports in the main executable are Windows system components.
        if unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) } == 0 {
            eprintln!(
                "Windows DLL search initialization failed: {}",
                std::io::Error::last_os_error()
            );
            std::process::exit(1);
        }
    }
    let started = Instant::now();
    #[cfg(windows)]
    if !std::env::args_os().any(|arg| arg == "--scheduled") {
        // Preserve redirected pipes; attach only when launched without an output handle.
        unsafe {
            use windows_sys::Win32::{
                Foundation::INVALID_HANDLE_VALUE,
                System::Console::{
                    AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
                },
            };
            let output = GetStdHandle(STD_OUTPUT_HANDLE);
            if output.is_null() || output == INVALID_HANDLE_VALUE {
                AttachConsole(ATTACH_PARENT_PROCESS);
            }
        }
    }
    let args = Cli::parse();
    let Some(command) = args.command else {
        Cli::command().print_help().unwrap();
        return;
    };
    let code = execute(command, args.config_dir.as_deref(), started).unwrap_or_else(|error| {
        eprintln!("{}", error_json(&error));
        1
    });
    if code != 0 {
        std::process::exit(code);
    }
}

fn print_json(value: &impl serde::Serialize) -> Result<(), ReportError> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn execute(
    command: Command,
    config_dir: Option<&Path>,
    started: Instant,
) -> Result<i32, ReportError> {
    if matches!(command, Command::BuildInfo) {
        println!(
            "{}",
            json!({
                "engine_build": env!("AI_DAILY_REPORT_BUILD"),
                "parser_content_identity": daily_parsers::PARSER_CONTENT_IDENTITY,
                "protocol_version": daily_parsers::pdf_wire::PDF_PROTOCOL_VERSION,
            })
        );
        return Ok(0);
    }
    if matches!(command, Command::Retired(_)) {
        return Err(ReportError::new("FEATURE_RETIRED", "周报、月报、批量补跑、覆盖修复和 OCR 工作流已退役；请使用 daily，历史报告仍可查询和恢复"));
    }
    let executable = std::env::current_exe()?;
    // A captured helper resolves relative paths against the installation that used them.
    let program_dir = match &command {
        Command::Task {
            command:
                TaskCommand::RollbackGuard {
                    candidate_root: Some(root),
                    ..
                },
        } => root.as_path(),
        _ => executable.parent().unwrap(),
    };
    let config = AppConfig::load(program_dir, config_dir)?;
    let now = Utc::now();
    match command {
        Command::Daily(args) => return execute_daily(args, &config, now, started),
        Command::Health(args) => return execute_health(args, &config, now),
        Command::Task { command } => execute_task(command, &config, now),
        Command::Search(args) => {
            let value = ai_daily_report::search::execute(&config, &args)?;
            println!("{}", ai_daily_report::search::render(&value, args.format));
            Ok(())
        }
        Command::List => {
            let app = App::open_history(config, now)?;
            print_json(&app.store.list_reports()?)
        }
        Command::Runs { target_date, limit } => {
            let app = App::open_history(config, now)?;
            print_json(&app.store.list_runs(
                target_date.as_ref().map(ToString::to_string).as_deref(),
                limit,
            )?)
        }
        Command::RepairOutput {
            target_date,
            run_id,
        } => {
            let app = App::open_history(config, now)?;
            let result = match (target_date, run_id) {
                (Some(date), None) => repair_output(&app, &date.to_string(), now)?,
                (None, Some(id)) => ai_daily_report::run::repair_by_id(&app, &id, now)?,
                _ => {
                    return Err(ReportError::new(
                        "COMMAND_INVALID",
                        "选择目标日期或运行编号",
                    ))
                }
            };
            print_json(&result)
        }
        Command::Doctor {
            strict: false,
            check_model: false,
        } => print_json(&config.config_check()),
        Command::Retired(_) | Command::BuildInfo => unreachable!(),
        Command::Cleanup { execute } => {
            let app = App::open_history(config, now)?;
            print_json(&ai_daily_report::maintenance::retention::cleanup(
                &app, now, execute,
            )?)
        }
        Command::Backup { output } => {
            let app = App::open_history(config, now)?;
            let _lock = app.acquire_report_lock()?;
            println!(
                "{}",
                json!({"path":output,"sha256":app.store.backup(&output)?})
            );
            Ok(())
        }
        Command::Doctor { check_model, .. } => {
            let app = if check_model {
                App::open(config, now)?
            } else {
                App::open_history(config, now)?
            };
            print_json(&operations::doctor(&app, check_model, now)?)
        }
    }?;
    Ok(0)
}

fn execute_daily(
    args: DailyArgs,
    config: &AppConfig,
    now: DateTime<Utc>,
    started: Instant,
) -> Result<i32, ReportError> {
    let scheduled = args.scheduled;
    let run_id = new_run_id();
    let mut active = LogContext::default();
    let mut target_date = None;
    let result = (|| {
        let request =
            Command::Daily(args).report_request(config, now, run_id.clone(), String::new())?;
        target_date = Some(request.context.target_date.to_string());
        let app = App::open_started(config.clone(), now, started)?;
        let outcome = active.run_report(request, &app)?;
        let mut data = serde_json::to_value(&outcome)?;
        if scheduled {
            data["new_model_calls"] =
                (outcome.model_calls.saturating_sub(active.prior_model_calls)).into();
        }
        Ok(data)
    })();
    let log = if scheduled {
        append_scheduled_log(
            config,
            "daily",
            started.elapsed().as_millis() as u64,
            Some(active.run_id.as_deref().unwrap_or(&run_id)),
            target_date.as_deref(),
            &result,
        )
    } else {
        Ok(())
    };
    drop(active);
    let status = match result {
        Ok(mut value) => {
            if let (Some(map), Err(error)) = (value.as_object_mut(), &log) {
                map.insert("scheduled_log_error".into(), error_json(error));
            }
            print_json(&value)?;
            Ok(0)
        }
        Err(error) => Err(error),
    };
    scheduled_exit(status, log)
}

fn execute_health(
    args: HealthArgs,
    config: &AppConfig,
    now: DateTime<Utc>,
) -> Result<i32, ReportError> {
    let target = match args.target_date {
        Some(target) => target,
        None => ai_daily_report::types::target_date(now, None, true, config.schedule.due_time()?)?,
    };
    let started = Instant::now();
    let report = health::check(config, target, now)?;
    if args.scheduled {
        health::persist(&report)?;
    }
    if let Some(path) = &args.output {
        health::write_report(&report, path)?;
    }
    let log = if args.scheduled {
        let value = serde_json::to_value(&report)?;
        append_scheduled_log(
            config,
            "health",
            started.elapsed().as_millis() as u64,
            None,
            Some(&target.to_string()),
            &Ok(value),
        )
    } else {
        Ok(())
    };
    println!("{}", health::render(&report, args.format));
    scheduled_exit(Ok(health::exit_code(&report)), log)
}

fn execute_task(
    command: TaskCommand,
    config: &AppConfig,
    now: DateTime<Utc>,
) -> Result<(), ReportError> {
    match command {
        TaskCommand::RollbackGuard {
            previous_config_dir,
            previous_root,
            identity_only,
            ..
        } => {
            let prior_config = previous_config_dir.as_deref();
            let prior_root = previous_root.as_deref();
            if identity_only {
                let identity = rollback::target_identity(config, prior_config, prior_root)?;
                println!("{}", json!({"target_sha256": identity}));
                Ok(())
            } else {
                rollback::guard(config, prior_config, prior_root)
            }
        }
        TaskCommand::Plan { sid, kind } => {
            print_json(&operations::task_plan_kind(config, &sid, now, &kind)?)
        }
    }
}
