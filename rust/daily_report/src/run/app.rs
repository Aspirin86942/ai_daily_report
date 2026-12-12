use crate::scan::{ScanRequest, ScanResult, Scanner};
use crate::{
    config::{AppConfig, Recovery},
    infra::locking::ReportLock,
    model::transport::{HttpTransport, ModelTransport},
    publish::Publisher,
    snapshots::SnapshotStore,
    store::{RunRecord, Store},
    types::{ReportOutcome, ReportRequest, RunPhase},
    ReportError,
};
use chrono::{DateTime, Utc};
use std::{
    fs,
    sync::OnceLock,
    time::{Duration, Instant},
};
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
        let processing = if maintain && config.personal_scan() {
            Some(crate::processing_cache::ProcessingSession::acquire(
                &config.paths.data_dir,
                now,
                started + Recovery::PERSONAL_APP_BUDGET,
            )?)
        } else {
            None
        };
        let path = config.reports_db_path();
        let work_deadline = started + Recovery::PERSONAL_WORK_BUDGET;
        let wait = if processing.is_some() {
            config.recovery.personal_lock_wait_until(work_deadline)
        } else {
            Duration::from_secs_f64(config.recovery.lock_wait_seconds)
        };
        let lock = ReportLock::acquire(&path, &config.report.scope_id, wait)?;
        let store = Store::open_locked(&path, now, &lock)?;
        if let Some(session) = &processing {
            session.prune_snapshots()?;
            store.compact_personal_until(
                now,
                &session.snapshots_dir(),
                work_deadline.min(Instant::now() + Duration::from_secs(2)),
            )?;
        }
        let open_snapshots = if maintain {
            SnapshotStore::new
        } else {
            SnapshotStore::retained
        };
        let snapshots = open_snapshots(
            config.run_snapshots_dir(),
            config
                .retention
                .snapshot_max_mib
                .saturating_mul(1024 * 1024),
        )?;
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
    pub fn acquire_report_lock(&self) -> Result<ReportLock, ReportError> {
        ReportLock::acquire(
            &self.store.path,
            &self.config.report.scope_id,
            Duration::from_secs(5),
        )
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

pub(super) fn path_text(path: &std::path::Path) -> Result<String, ReportError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| ReportError::new("PATH_INVALID", "路径不是有效文字"))
}

pub fn repair_run(app: &App, id: &str, now: DateTime<Utc>) -> Result<ReportOutcome, ReportError> {
    repair_record(app, app.store.get(id)?, now, false)
}

pub(super) fn repair_record(
    app: &App,
    run: RunRecord,
    now: DateTime<Utc>,
    require_installed: bool,
) -> Result<ReportOutcome, ReportError> {
    let missing = || ReportError::new("REPORT_NOT_STAGED", "报告正文或质量记录缺失");
    let quality = run.quality.clone().ok_or_else(missing)?;
    let path = Publisher::new(&app.config.paths.reports_dir, &app.store)?.publish_record(
        &run,
        now,
        Some(&app.config),
        require_installed,
    )?;
    Ok(ReportOutcome {
        run_id: run.run_id,
        target_date: run.target_date,
        quality,
        markdown: run.markdown.ok_or_else(missing)?,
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
    let _lock = app.acquire_report_lock()?;
    let current = app.store.current(date)?;
    let run = app
        .store
        .pending(Some(date))?
        .into_iter()
        .find(|r| {
            r.phase == RunPhase::DbCommitted
                && r.previous_run_id.as_ref() == current.as_ref().map(|current| &current.run_id)
        })
        .or(current)
        .ok_or_else(|| ReportError::new("REPORT_NOT_STAGED", "目标日期没有可恢复的正文"))?;
    repair_record(app, run, now, false)
}
pub fn repair_by_id(app: &App, id: &str, now: DateTime<Utc>) -> Result<ReportOutcome, ReportError> {
    let _lock = app.acquire_report_lock()?;
    repair_run(app, id, now)
}
