pub mod cli;
pub mod config;
pub mod evidence;
pub mod health;
pub mod infra;
pub mod maintenance;
pub mod model;
pub mod operations;
pub mod personal_recovery;
pub mod processing_cache;
pub mod publish;
pub mod reports;
pub mod run;
pub mod scan;
pub mod search;
pub mod snapshots;
pub mod store;
pub mod types;

#[cfg(all(test, any(windows, unix)))]
#[path = "../../test_support/redirect.rs"]
pub mod test_redirect;

pub(crate) const MODEL_TIMEOUT: &str = "MODEL_TIMEOUT";
pub(crate) const MODEL_CONNECT_TIMEOUT: &str = "MODEL_CONNECT_TIMEOUT";
pub(crate) const MODEL_CONNECTION_FAILED: &str = "MODEL_CONNECTION_FAILED";
pub(crate) const MODEL_RESPONSE_INTERRUPTED: &str = "MODEL_RESPONSE_INTERRUPTED";

#[derive(Debug, thiserror::Error)]
#[error("{code}: {message}")]
pub struct ReportError {
    pub code: &'static str,
    pub message: String,
}

impl ReportError {
    /// 命令行与调度日志共享的错误字段，调用方只补充自己的执行上下文。
    pub fn as_json(&self) -> serde_json::Value {
        serde_json::json!({
            "error_code": self.code,
            "message": self.message,
            "retryable": self.retryable(),
        })
    }

    pub fn retryable(&self) -> bool {
        matches!(
            self.code,
            "REPORT_ALREADY_RUNNING"
                | "IO_FAILED"
                | "PROCESSING_READ_FAILED"
                | "MAGPIE_UNAVAILABLE"
                | MODEL_CONNECTION_FAILED
                | MODEL_CONNECT_TIMEOUT
                | MODEL_RESPONSE_INTERRUPTED
                | MODEL_TIMEOUT
        )
    }
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl From<std::io::Error> for ReportError {
    fn from(value: std::io::Error) -> Self {
        Self::new("IO_FAILED", value.to_string())
    }
}

impl From<serde_json::Error> for ReportError {
    fn from(value: serde_json::Error) -> Self {
        Self::new("JSON_INVALID", value.to_string())
    }
}
