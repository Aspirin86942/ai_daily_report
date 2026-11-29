mod input;
pub mod personal;
mod personal_scan;
use crate::scan::{ScanRequest, ScanResult, Scanner};
use crate::{
    config::AppConfig,
    infra::locking::ReportLock,
    model::transport::{HttpTransport, ModelTransport},
    publish::Publisher,
    snapshots::SnapshotStore,
    store::Store,
    types::{ReportOutcome, ReportRequest, RunPhase},
    ReportError,
};
use chrono::{DateTime, Utc};
use daily_parsers::settings::ReportMode;
use std::{
    fs,
    sync::OnceLock,
    time::{Duration, Instant},
};
pub(crate) const PERSONAL_WORK_BUDGET: Duration = Duration::from_secs(270);
pub(crate) const PERSONAL_APP_BUDGET: Duration = Duration::from_secs(300);
pub struct App {
    pub processing: Option<crate::processing_cache::ProcessingSession>,
    pub started: Instant,
    pub config: AppConfig,
    pub store: Store,
    pub snapshots: SnapshotStore,
    pub transport: Box<dyn ModelTransport>,
    scanner: OnceLock<Scanner>,
}

impl<'a> From<&'a App> for crate::maintenance::retention::RetentionInputs<'a> {
    fn from(app: &'a App) -> Self {
        Self {
            policy: &app.config.retention,
            scope_id: &app.config.report.scope_id,
            store: &app.store,
            snapshots: &app.snapshots,
            processing: app.processing.as_ref(),
        }
    }
}

impl App {
    pub fn open(config: AppConfig, now: DateTime<Utc>) -> Result<Self, ReportError> {
        Self::open_started(config, now, Instant::now())
    }
    pub fn open_started(
        config: AppConfig,
        now: DateTime<Utc>,
        started: Instant,
    ) -> Result<Self, ReportError> {
        Self::open_inner(config, now, started, true)
    }
    pub fn open_history(config: AppConfig, now: DateTime<Utc>) -> Result<Self, ReportError> {
        Self::open_inner(config, now, Instant::now(), false)
    }
    fn open_inner(
        config: AppConfig,
        now: DateTime<Utc>,
        started: Instant,
        maintain: bool,
    ) -> Result<Self, ReportError> {
        let processing =
            if maintain && config.report.profile == crate::config::ReportProfile::Personal {
                Some(crate::processing_cache::ProcessingSession::acquire(
                    &config.paths.data_dir,
                    now,
                    started + PERSONAL_APP_BUDGET,
                )?)
            } else {
                None
            };
        let path = config.reports_db_path();
        let lock = ReportLock::acquire(
            &path,
            &config.report.scope_id,
            if processing.is_some() {
                Duration::from_secs(5)
                    .min((started + PERSONAL_WORK_BUDGET).saturating_duration_since(Instant::now()))
            } else {
                Duration::from_secs_f64(config.recovery.lock_wait_seconds)
            },
        )?;
        let store = Store::open_locked(&path, now, &lock)?;
        if let Some(session) = &processing {
            session.prune_snapshots()?;
            store.compact_personal_until(
                now,
                &session.quota.root.join("snapshots"),
                (started + PERSONAL_WORK_BUDGET).min(Instant::now() + Duration::from_secs(2)),
            )?;
        }
        let snapshot_root = config.run_snapshots_dir();
        let snapshots = if maintain {
            SnapshotStore::new(
                snapshot_root,
                config
                    .retention
                    .snapshot_max_mib
                    .saturating_mul(1024 * 1024),
            )?
        } else {
            SnapshotStore::retained(
                snapshot_root,
                config
                    .retention
                    .snapshot_max_mib
                    .saturating_mul(1024 * 1024),
            )?
        };
        let transport = Box::new(HttpTransport::new(&config));
        Ok(Self {
            processing,
            started,
            config,
            store,
            snapshots,
            transport,
            scanner: OnceLock::new(),
        })
    }
    pub fn fingerprint(&self, recovery: bool) -> Result<String, ReportError> {
        self.config.fingerprint(recovery)
    }
    pub fn scan(&self, request: &ReportRequest) -> Result<ScanResult, ReportError> {
        if self.scanner.get().is_none() {
            fs::create_dir_all(self.config.index_db_path.parent().unwrap())?;
            let scanner = Scanner::open(self.config.scanner_config())
                .map_err(|_| ReportError::new("SCANNER_UNAVAILABLE", "原生扫描器初始化失败"))?;
            let _ = self.scanner.set(scanner);
        }
        self.scanner
            .get()
            .unwrap()
            .build_context(&ScanRequest {
                start_date: request.period.start,
                end_date: request.period.end,
                utc_window: None,
            })
            .map_err(|_| ReportError::new("SCANNER_UNAVAILABLE", "原生扫描操作失败"))
    }
}

fn path_text(path: &std::path::Path) -> Result<String, ReportError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| ReportError::new("PATH_INVALID", "路径不是有效文字"))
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
    personal::run(request, app, app.started)
}

pub fn run_daily(request: ReportRequest, app: &App) -> Result<ReportOutcome, ReportError> {
    run_report(request, app)
}
pub fn repair_run(app: &App, id: &str, now: DateTime<Utc>) -> Result<ReportOutcome, ReportError> {
    let path = Publisher::new(&app.config.paths.reports_dir, &app.store)?.publish_with_config(
        id,
        now,
        &app.config,
    )?;
    let run = app.store.get(id)?;
    Ok(ReportOutcome {
        run_id: id.into(),
        target_date: run.target_date,
        quality: run.quality.unwrap(),
        markdown: run.markdown.unwrap(),
        output_path: Some(path),
        action: "repaired".into(),
        model_calls: 0,
    })
}
pub fn repair_output(
    app: &App,
    date: &str,
    now: DateTime<Utc>,
) -> Result<ReportOutcome, ReportError> {
    crate::types::parse_date(date)?;
    let _lock = ReportLock::acquire(
        &app.store.path,
        &app.config.report.scope_id,
        Duration::from_secs_f64(app.config.recovery.lock_wait_seconds),
    )?;
    let run = app
        .store
        .pending(Some(date))?
        .into_iter()
        .find(|r| r.phase == RunPhase::DbCommitted)
        .or(app.store.current(date)?)
        .ok_or_else(|| ReportError::new("REPORT_NOT_STAGED", "目标日期没有可恢复的正文"))?;
    repair_run(app, &run.run_id, now)
}
pub fn repair_by_id(app: &App, id: &str, now: DateTime<Utc>) -> Result<ReportOutcome, ReportError> {
    let _lock = ReportLock::acquire(
        &app.store.path,
        &app.config.report.scope_id,
        Duration::from_secs_f64(app.config.recovery.lock_wait_seconds),
    )?;
    repair_run(app, id, now)
}
