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

#[derive(Debug, thiserror::Error)]
#[error("{code}: {message}")]
pub struct ReportError {
    pub code: &'static str,
    pub message: String,
}

impl ReportError {
    // 仅集中决定重试行为的错误码。其他错误由各自业务模块定义。
    pub(crate) const REPORT_ALREADY_RUNNING: &str = "REPORT_ALREADY_RUNNING";
    pub(crate) const IO_FAILED: &str = "IO_FAILED";
    pub(crate) const PROCESSING_READ_FAILED: &str = "PROCESSING_READ_FAILED";
    pub(crate) const MAGPIE_UNAVAILABLE: &str = "MAGPIE_UNAVAILABLE";
    pub(crate) const MODEL_CONNECTION_FAILED: &str = "MODEL_CONNECTION_FAILED";
    pub(crate) const MODEL_CONNECT_TIMEOUT: &str = "MODEL_CONNECT_TIMEOUT";
    pub(crate) const MODEL_RESPONSE_INTERRUPTED: &str = "MODEL_RESPONSE_INTERRUPTED";
    pub(crate) const MODEL_TIMEOUT: &str = "MODEL_TIMEOUT";

    // 仅模型步骤可以按配置重试无效输出，不建议调度器重跑整次任务。
    pub(crate) const MODEL_RESPONSE_INVALID: &str = "MODEL_RESPONSE_INVALID";

    pub(crate) fn invalid_model_response() -> Self {
        Self::new(
            Self::MODEL_RESPONSE_INVALID,
            "模型响应结构、内容范围或引用无效",
        )
    }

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
            Self::REPORT_ALREADY_RUNNING
                | Self::IO_FAILED
                | Self::PROCESSING_READ_FAILED
                | Self::MAGPIE_UNAVAILABLE
                | Self::MODEL_CONNECTION_FAILED
                | Self::MODEL_CONNECT_TIMEOUT
                | Self::MODEL_RESPONSE_INTERRUPTED
                | Self::MODEL_TIMEOUT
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
        Self::new(Self::IO_FAILED, value.to_string())
    }
}

impl From<serde_json::Error> for ReportError {
    fn from(value: serde_json::Error) -> Self {
        Self::new("JSON_INVALID", value.to_string())
    }
}
