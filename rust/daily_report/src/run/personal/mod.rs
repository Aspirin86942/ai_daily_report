use daily_parsers::settings::ReportMode;
mod input;
mod legacy;
mod transport;

use super::app::{path_text, repair_run, App, PERSONAL_APP_BUDGET, PERSONAL_WORK_BUDGET};
use crate::{
    evidence::{denied_sources, permission_denied},
    infra::{
        json::{fingerprint, read_frozen_report_json},
        locking::ReportLock,
    },
    model::{generate, ModelRunner},
    processing_cache::check_deadline,
    publish::Publisher,
    reports::data::CoverageGap,
    snapshots::{SnapshotRef, SnapshotStore},
    store::{RunRecord, StagedReport},
    types::{ReportOutcome, ReportRequest, ReportSource, RunPhase},
    ReportError,
};
use chrono::Utc;
pub(super) use input::new_input;
pub(crate) use input::prepare_model_check;
use input::FrozenPersonalInput;
pub use input::PersonalInput;
use serde_json::json;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use transport::PersonalTransport;

pub(crate) fn snapshots(app: &App) -> Result<SnapshotStore, ReportError> {
    let session = app.processing.as_ref().ok_or_else(|| {
        ReportError::new("RECOVERY_CONFIG_CHANGED", "个人日报恢复需要 personal 配置")
    })?;
    SnapshotStore::with_quota(
        session.snapshots_dir(),
        crate::processing_cache::MAX_BYTES,
        Arc::clone(&session.quota),
    )
}

pub fn run(
    mut request: ReportRequest,
    app: &App,
    started: Instant,
) -> Result<ReportOutcome, ReportError> {
    if request.period.source != ReportSource::Scan {
        return Err(ReportError::new(
            "PERSONAL_SOURCE_INVALID",
            "个人日报需要 scan 来源",
        ));
    }
    let deadline = started + PERSONAL_WORK_BUDGET;
    check_deadline(deadline)?;
    let lock = lock_until(app, deadline)?;
    app.store
        .recover_interrupted(request.context.started_at, &lock)?;
    request.context.config_fingerprint = app.fingerprint(false)?;
    let date = request.context.target_date.to_string();
    if request.regeneration_reason.is_some() && request.input.is_empty() {
        if let Some(report) = app.store.current(&date)?.and_then(|r| r.report_json) {
            let report = read_frozen_report_json(&report)?;
            request.input = report["user_notes"].as_str().unwrap_or("").to_owned();
        }
    }
    let save = request.save && !request.dry_run;
    if save && request.regeneration_reason.is_none() {
        if let Some(current) = app.store.current(&date)? {
            let mut result = repair_run(app, &current.run_id, Utc::now())?;
            result.action = "existing".into();
            return Ok(result);
        }
        for pending in app.store.pending(Some(&date))? {
            if !app.store.is_personal_run(&pending.run_id)? {
                continue;
            }
            return resume_pending(app, &pending, &lock, started);
        }
    }
    if request.scheduled {
        app.store.activate(request.context.target_date)?;
    }
    let id = &request.context.run_id;
    app.store.create_personal(
        &request.context,
        if save { "report" } else { "preview" },
        id,
        request.regeneration_reason.as_deref(),
        request.context.started_at,
    )?;
    let result = (|| {
        app.store.set_scanning(id, Utc::now())?;
        let selection = super::personal_scan::prepare(app, &request)?;
        let kind = if request.dry_run || selection.materials.is_empty() {
            "personal-input"
        } else {
            "personal-materials"
        };
        let mut input = new_input(app, request.context.clone(), selection)?;
        if request.dry_run {
            check_deadline(deadline)?;
            if let Err(error) = input.bounded_attachment(&app.config.report.root_alias) {
                if error.code != "PERSONAL_REPORT_TOO_LARGE" {
                    return Err(error);
                }
                input.selection.gaps.push(CoverageGap::new(
                    error.code,
                    "publish",
                    None,
                    &error.message,
                ));
            }
        }
        let snapshots = snapshots(app)?;
        let reference = input.save(&snapshots, kind)?;
        // Commit all approved blocks and their source rows before selecting any model input.
        app.store.prepare(
            id,
            &reference,
            &input.input_fingerprint,
            &input
                .selection
                .sources()
                .map(serde_json::to_value)
                .collect::<Result<Vec<_>, _>>()?,
            Utc::now(),
        )?;
        check_deadline(deadline)?;
        if request.dry_run {
            app.store.finish_scan_preview(id, "partial", Utc::now())?;
            return Ok(ReportOutcome {
                run_id: id.clone(),
                target_date: date,
                quality: "scan_only".into(),
                markdown: serde_json::to_string_pretty(&input.selection)?,
                output_path: None,
                action: "dry_run".into(),
                model_calls: 0,
            });
        }
        finish_frozen(
            app,
            id,
            started,
            deadline,
            &snapshots,
            Some((reference, input)),
        )
    })();
    if let Err(e) = &result {
        app.store.fail(id, e.code, false, Utc::now())?;
    }
    result
}

/// Resume the saved run under the report lock, recording any failure against that run.
pub fn resume_pending(
    app: &App,
    pending: &RunRecord,
    _lock: &ReportLock,
    started: Instant,
) -> Result<ReportOutcome, ReportError> {
    if pending.phase == RunPhase::DbCommitted {
        return repair_run(app, &pending.run_id, Utc::now());
    }
    app.store.resume(&pending.run_id, Utc::now())?;
    let result = snapshots(app).and_then(|store| {
        finish_frozen(
            app,
            &pending.run_id,
            started,
            started + PERSONAL_WORK_BUDGET,
            &store,
            None,
        )
    });
    if let Err(e) = &result {
        app.store.fail(&pending.run_id, e.code, false, Utc::now())?;
    }
    result
}

fn lock_until(app: &App, deadline: Instant) -> Result<ReportLock, ReportError> {
    ReportLock::acquire(
        &app.store.path,
        &app.config.report.scope_id,
        Duration::from_secs(5).min(deadline.saturating_duration_since(Instant::now())),
    )
}

fn finish_frozen(
    app: &App,
    id: &str,
    started: Instant,
    deadline: Instant,
    snapshots: &SnapshotStore,
    just_saved: Option<(SnapshotRef, PersonalInput)>,
) -> Result<ReportOutcome, ReportError> {
    let (run, input, attachment) = FrozenPersonalInput::load(app, id, snapshots, just_saved)?
        .into_report_input(app, snapshots, deadline)?;
    let bounded = input.bounded();
    let root_alias = &app.config.report.root_alias;
    let generated = if let Some(plan) = &input.plan {
        let transport = PersonalTransport {
            app,
            selection: &input.selection,
            plan,
            deadline,
            snapshot_bytes: 2 * plan.bytes()?.len() as u64
                + crate::snapshots::RESPONSE_RESERVATION_BYTES,
        };
        let runner = ModelRunner {
            store: &app.store,
            snapshots,
            transport: &transport,
            llm: &app.config.llm,
            allow_new_calls: app
                .config
                .matches_personal_fingerprint(&run.config_fingerprint, false)?,
            run_id: id,
            started_at: Utc::now()
                - chrono::Duration::from_std(started.elapsed()).unwrap_or_default(),
            started,
            deadline,
        };
        Some(match generate(&runner, plan) {
            Err(error) if bounded => return Err(error),
            Ok(output) if bounded && output.items.is_empty() => {
                return Err(ReportError::new(
                    "PERSONAL_SUMMARY_UNAVAILABLE",
                    "模型未形成有效事项总结",
                ))
            }
            result => result,
        })
    } else {
        None
    };
    let mut report = input.report(root_alias, generated);
    if report.items.is_empty() {
        if let Some(current) = app
            .store
            .current(&run.target_date)?
            .filter(|r| r.run_id != id)
        {
            let previous = read_frozen_report_json(current.report_json.as_deref().unwrap_or("{}"))?;
            if previous["items"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
            {
                return Err(ReportError::new(
                    "PERSONAL_RECOVERY_INCOMPLETE",
                    "恢复未形成有效总结，保留已发布的有效内容",
                ));
            }
        }
    }
    if input.version >= 6 {
        let denied = denied_sources(&app.config, report.sources.iter())?;
        if !denied.is_empty() {
            if bounded
                || report
                    .items
                    .iter()
                    .flat_map(|item| &item.source_ids)
                    .any(|id| denied.contains(id))
            {
                return Err(permission_denied());
            }
            report
                .sources
                .retain(|source| !denied.contains(&source.source_id));
            report.evidence.retain(|id, _| !denied.contains(id));
            report.quality = "partial".into();
            report.gaps.push(CoverageGap::new(
                "PUBLISH_PERMISSION_CHANGED",
                "publish",
                None,
                &format!(
                    "{} 个补充材料块的使用权限已变更，发布时已省略。",
                    denied.len()
                ),
            ));
        }
    }
    let markdown = input.render_with_attachment(&mut report, attachment)?;
    check_deadline(started + PERSONAL_APP_BUDGET)?;
    let value = serde_json::to_value(&report)?;
    let now = Utc::now();
    let (output_path, action, markdown) = if run.run_kind == "preview" {
        let preview = if bounded {
            report.render_bounded_output(&input.template, true)?
        } else {
            report.render_preview(&input.template)?
        };
        app.store.finish_preview(id, &value, &markdown, now)?;
        (None, "preview", preview)
    } else {
        let publisher = Publisher::new(&app.config.paths.reports_dir, &app.store)?;
        let path = publisher.output_path(&report.date)?;
        app.store.stage_report(id,&StagedReport {
            report:&value,markdown:&markdown,output_path:&path_text(&path)?,
            publication_fingerprint:&fingerprint(&json!({"input":input.input_fingerprint,"report":value,"template":input.template}))?,
        },now)?;
        (
            Some(publisher.publish_with_config(id, now, &app.config)?),
            "published",
            markdown,
        )
    };
    let model_calls = app.store.calls(id)?.len() as u64;
    app.store.compact_personal_until(
        now,
        &snapshots.root,
        (started + PERSONAL_APP_BUDGET).min(Instant::now() + Duration::from_secs(2)),
    )?;
    Ok(ReportOutcome {
        run_id: id.into(),
        target_date: report.date,
        quality: report.quality,
        markdown,
        output_path,
        action: action.into(),
        model_calls,
    })
}

pub fn run_report(request: ReportRequest, app: &App) -> Result<ReportOutcome, ReportError> {
    if request.period.mode != ReportMode::Daily
        || app.config.report.profile != crate::config::ReportProfile::Personal
    {
        return Err(ReportError::new(
            "FEATURE_RETIRED",
            "当前程序只生成个人日报",
        ));
    }
    run(request, app, app.started)
}

pub fn run_daily(request: ReportRequest, app: &App) -> Result<ReportOutcome, ReportError> {
    run_report(request, app)
}
