use crate::ReportError;
use chrono::NaiveTime;
use daily_parsers::settings::ScannerSettings;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, Instant},
};

pub(crate) const MAGPIE_BASE_URL: &str = "http://127.0.0.1:3425/v1";

// 路由只在进程内使用。凭据和代理只属于普通网关，不参与序列化或调试输出。
pub(crate) enum ModelRoute<T> {
    Gateway {
        api_key: T,
        http_proxy: T,
        https_proxy: T,
    },
    Magpie {
        catalog_url: String,
        model: T,
        native_endpoint: &'static str,
    },
}

impl<T: AsRef<str>> ModelRoute<T> {
    pub(crate) fn missing_credential(&self) -> bool {
        matches!(self, Self::Gateway { api_key, .. } if api_key.as_ref().is_empty())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Paths {
    pub work_dir: PathBuf,
    pub data_dir: PathBuf,
    pub reports_dir: PathBuf,
    pub db_dir: PathBuf,
    pub log_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Llm {
    pub provider: String,
    pub model_id: String,
    pub base_url: String,
    // 默认不序列化，保持普通网关和历史冻结计划的指纹。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local_magpie: bool,
    pub temperature: f64,
    pub max_tokens: u64,
    pub facts_max_tokens: u64,
    pub max_retries: u32,
    pub request_timeout_seconds: f64,
    pub response_format: String,
    pub thinking_mode: Option<String>,
    pub thinking_parameter_location: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    pub max_request_utf8_bytes: usize,
    pub max_sources_per_batch: usize,
    pub max_batches: usize,
    pub context_window_tokens: Option<u64>,
    pub verified_max_output_tokens: Option<u64>,
    pub truncation_policy: String,
    pub max_strategy_changes: u32,
    #[serde(default = "default_invalid_response_retries")]
    pub invalid_response_retries: u32,
}

fn default_invalid_response_retries() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportSettings {
    #[serde(default, skip_serializing_if = "ReportProfile::is_evidence")]
    pub profile: ReportProfile,
    pub scope_id: String,
    pub root_alias: String,
    pub timezone: String,
    pub default_target: String,
    pub notes_dir: PathBuf,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportProfile {
    #[default]
    Evidence,
    Personal,
}

impl ReportProfile {
    pub fn is_evidence(&self) -> bool {
        *self == Self::Evidence
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recovery {
    #[serde(default = "default_model_workers")]
    pub model_workers: u8,
    pub missed_days_policy: String,
    pub run_budget_seconds: u64,
    pub lock_wait_seconds: f64,
}

impl Recovery {
    pub(crate) const PERSONAL_APP_BUDGET: Duration = Duration::from_secs(300);
    // The remaining 30 seconds are available for publication and status writes.
    pub(crate) const PERSONAL_WORK_BUDGET: Duration = Duration::from_secs(270);
    const PERSONAL_LOCK_LIMIT: Duration = Duration::from_secs(5);

    pub(super) fn apply_personal_limits(&mut self) {
        self.run_budget_seconds = Self::PERSONAL_APP_BUDGET.as_secs();
        self.lock_wait_seconds = self
            .lock_wait_seconds
            .min(Self::PERSONAL_LOCK_LIMIT.as_secs_f64());
        self.model_workers = 1;
    }

    pub(crate) fn personal_lock_wait_until(&self, deadline: Instant) -> Duration {
        Duration::from_secs_f64(self.lock_wait_seconds)
            .min(Self::PERSONAL_LOCK_LIMIT)
            .min(deadline.saturating_duration_since(Instant::now()))
    }
}

fn default_model_workers() -> u8 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Retention {
    pub input_snapshot_days: u64,
    pub terminal_run_days: u64,
    pub snapshot_max_mib: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    pub task_name: String,
    pub local_time: String,
    pub logon_catchup: bool,
    pub wake_to_run: bool,
    pub allow_on_battery: bool,
    pub stop_on_battery: bool,
    pub restart_count: u32,
    pub restart_interval_minutes: u32,
    pub execution_limit_minutes: u32,
}

impl Schedule {
    pub fn health_task_name(&self) -> String {
        format!("{} Health", self.task_name)
    }

    pub fn due_time(&self) -> Result<NaiveTime, ReportError> {
        let time = NaiveTime::parse_from_str(&self.local_time, "%H:%M")
            .map_err(|_| invalid("schedule.local_time"))?;
        if time.format("%H:%M").to_string() != self.local_time {
            return Err(invalid("schedule.local_time"));
        }
        Ok(time)
    }
}

/// Model permissions and settings used to inspect retained archive evidence.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ArchiveSettings {
    pub compress_extractions: bool,
    pub roots: Vec<PathBuf>,
    pub model_roots: Vec<PathBuf>,
    pub allow_work_dir_for_model: bool,
    pub model_ignored_prefixes: Vec<String>,
    /// These four parameters identify historical extractions; they start no workers.
    pub worker_memory_mib: u64,
    pub parse_seconds: u64,
    pub max_input_mib: u64,
    pub max_output_mib: u64,
    /// Keys are worksheet/table labels; values are exact header names.
    pub table_keys: BTreeMap<String, Vec<String>>,
}

impl Default for ArchiveSettings {
    fn default() -> Self {
        Self {
            compress_extractions: true,
            roots: vec![],
            model_roots: vec![],
            allow_work_dir_for_model: true,
            model_ignored_prefixes: vec![".tmp-".into()],
            worker_memory_mib: 512,
            parse_seconds: 300,
            max_input_mib: 512,
            max_output_mib: 256,
            table_keys: BTreeMap::new(),
        }
    }
}

#[derive(Clone)]
pub struct AppConfig {
    pub program_dir: PathBuf,
    pub config_dir: PathBuf,
    pub paths: Paths,
    pub llm: Llm,
    pub report: ReportSettings,
    pub recovery: Recovery,
    pub retention: Retention,
    pub schedule: Schedule,
    pub scanner: ScannerSettings,
    pub archive: ArchiveSettings,
    pub index_db_path: PathBuf,
    pub pdf_worker_path: PathBuf,
    pub proxy_http: String,
    pub proxy_https: String,
    pub(super) api_key: String,
}

impl std::fmt::Debug for AppConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppConfig")
            .field("config_dir", &self.config_dir)
            .finish_non_exhaustive()
    }
}

pub(super) fn invalid(field: &str) -> ReportError {
    ReportError::new("CONFIG_INVALID", format!("请检查配置项 {field}"))
}

impl AppConfig {
    pub fn reports_db_path(&self) -> PathBuf {
        self.paths.db_dir.join(crate::types::REPORTS_DB_FILENAME)
    }

    pub fn search_db_path(&self) -> PathBuf {
        self.paths.db_dir.join(crate::types::SEARCH_DB_FILENAME)
    }

    pub fn daily_cache_dir(&self) -> PathBuf {
        self.paths.data_dir.join(crate::types::DAILY_CACHE_DIR)
    }

    pub fn run_snapshots_dir(&self) -> PathBuf {
        self.paths.data_dir.join(crate::types::RUN_SNAPSHOTS_DIR)
    }

    pub fn api_key(&self) -> &str {
        &self.api_key
    }

    pub(crate) fn scanner_config(&self) -> crate::scan::ScannerConfig {
        crate::scan::ScannerConfig {
            work_dir: self.paths.work_dir.clone(),
            scan_db_path: self.index_db_path.clone(),
            scanner_settings: self.scanner.clone(),
            pdf_worker_path: self.pdf_worker_path.clone(),
        }
    }

    pub fn personal_scan(&self) -> bool {
        self.report.profile == ReportProfile::Personal
    }
}

pub(crate) fn valid_endpoint_url(endpoint: &str) -> bool {
    reqwest::Url::parse(endpoint).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personal_lock_wait_is_exact_for_zero_and_the_hard_limit() {
        let mut recovery = Recovery {
            lock_wait_seconds: 0.0,
            model_workers: 1,
            missed_days_policy: String::new(),
            run_budget_seconds: 300,
        };
        let deadline = Instant::now() + Recovery::PERSONAL_WORK_BUDGET;
        assert_eq!(recovery.personal_lock_wait_until(deadline), Duration::ZERO);
        recovery.lock_wait_seconds = 60.0;
        assert_eq!(
            recovery.personal_lock_wait_until(deadline),
            Duration::from_secs(5)
        );
        assert_eq!(
            recovery.personal_lock_wait_until(Instant::now()),
            Duration::ZERO
        );
    }
}
