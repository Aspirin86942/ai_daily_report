use super::schema::{invalid, valid_endpoint_url, AppConfig, Llm, ModelRoute, MAGPIE_BASE_URL};
use crate::{
    infra::json::fingerprint,
    types::{shanghai, DEFAULT_SCOPE_ID, DEFAULT_TIMEZONE},
    ReportError,
};
use chrono::Utc;
use daily_parsers::settings::ReportMode;
use serde_json::{json, Value};

fn chat_endpoint(base: &str) -> String {
    format!("{base}/chat/completions")
}

impl Llm {
    fn api_base(&self) -> &str {
        match self.base_url.trim() {
            "" if self.provider == "deepseek" => "https://api.deepseek.com",
            "" => "https://api.openai.com/v1",
            url => url.trim_end_matches('/'),
        }
    }

    fn magpie_native_endpoint(&self) -> Result<Option<&'static str>, ReportError> {
        let base = self.api_base();
        let bochu = self.model_id.starts_with("bochu/deepseek");
        let codex = self.model_id.strip_prefix("codex/");
        if !self.local_magpie {
            // 比较实际请求地址。先规范化基础地址会漏掉以 /. 或 /.. 结尾的等价路径。
            // 同地址的历史 openai/* 网关仍走原认证流程。
            if (bochu || codex.is_some())
                && url::Url::parse(&chat_endpoint(base))
                    .is_ok_and(|url| url.as_str() == chat_endpoint(MAGPIE_BASE_URL))
            {
                return Err(invalid("llm.local_magpie"));
            }
            return Ok(None);
        }
        // 主动启用本机路由时仍要求固定地址，与 Windows 任务读回契约一致。
        if base != MAGPIE_BASE_URL {
            return Err(invalid("llm.local_magpie"));
        }
        // 目录记录上游原生接口。两种本机模型都通过 Magpie 的 Chat 入口发送。
        match self.provider.as_str() {
            "deepseek" if bochu => Ok(Some("/v1/chat/completions")),
            "openai"
                if codex.is_some_and(|id| {
                    id.starts_with(|c: char| c.is_ascii_alphanumeric())
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                }) =>
            {
                Ok(Some("/v1/responses"))
            }
            _ => Err(invalid("llm.local_magpie")),
        }
    }

    pub(crate) fn verified_token_limits(&self) -> Result<(u64, u64), ReportError> {
        let context = self.context_window_tokens.ok_or_else(|| {
            ReportError::new("MODEL_CAPABILITY_UNVERIFIED", "模型上下文容量尚未确认")
        })?;
        let output = self.verified_max_output_tokens.ok_or_else(|| {
            ReportError::new("MODEL_CAPABILITY_UNVERIFIED", "模型输出容量尚未确认")
        })?;
        Ok((context, output))
    }
}

impl AppConfig {
    // 离线检查借用配置，延迟建立的 HTTP 客户端独立持有启动时的路由。
    pub(crate) fn model_route<'a, T: From<&'a str>>(
        &'a self,
    ) -> Result<ModelRoute<T>, ReportError> {
        Ok(match self.llm.magpie_native_endpoint()? {
            Some(native_endpoint) => ModelRoute::Magpie {
                catalog_url: format!("{MAGPIE_BASE_URL}/models"),
                model: self.llm.model_id.as_str().into(),
                native_endpoint,
            },
            None => ModelRoute::Gateway {
                api_key: self.api_key().into(),
                http_proxy: self.proxy_http.as_str().into(),
                https_proxy: self.proxy_https.as_str().into(),
            },
        })
    }

    pub fn fingerprint(&self, recovery: bool) -> Result<String, ReportError> {
        fingerprint(&self.fingerprint_fields(recovery)?)
    }

    fn fingerprint_fields(&self, recovery: bool) -> Result<Value, ReportError> {
        let mut llm = serde_json::to_value(&self.llm)?;
        if recovery {
            for key in [
                "max_retries",
                "invalid_response_retries",
                "request_timeout_seconds",
                "context_window_tokens",
                "verified_max_output_tokens",
            ] {
                llm.as_object_mut().unwrap().remove(key);
            }
        }
        Ok(json!({
            "version": 3,
            "report": self.report,
            "llm": llm,
            "scanner": self.scanner,
            "work_dir": self.paths.work_dir,
        }))
    }

    pub fn matches_personal_fingerprint(
        &self,
        expected: &str,
        recovery: bool,
    ) -> Result<bool, ReportError> {
        let mut fields = self.fingerprint_fields(recovery)?;
        if fingerprint(&fields)? == expected {
            return Ok(true);
        }
        if !self.personal_scan() {
            return Ok(false);
        }
        // Only the older character and worker ceilings can vary during replay.
        let current_chars = self.scanner.total_max_chars;
        let worker_caps = [2, 1].into_iter().filter(|cap| {
            self.scanner
                .max_workers
                .is_some_and(|workers| workers > *cap)
        });
        for worker_cap in std::iter::once(None).chain(worker_caps.map(Some)) {
            if let Some(cap) = worker_cap {
                fields["scanner"]["max_workers"] = json!(cap);
                fields["scanner"]["total_max_chars"] = json!(current_chars);
                if fingerprint(&fields)? == expected {
                    return Ok(true);
                }
            }
            for limit in [crate::types::HISTORICAL_FILE_CHARS as u64, 18_000] {
                if current_chars.is_none_or(|chars| chars <= limit) {
                    continue;
                }
                fields["scanner"]["total_max_chars"] = json!(limit);
                if fingerprint(&fields)? == expected {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub fn endpoint(&self) -> String {
        chat_endpoint(self.llm.api_base())
    }

    pub fn validate(&self) -> Result<(), ReportError> {
        if !(1..=4).contains(&self.recovery.model_workers) {
            return Err(invalid("recovery.model_workers"));
        }
        let llm = &self.llm;
        if !["deepseek", "openai"].contains(&llm.provider.as_str())
            || llm.model_id.trim().is_empty()
        {
            return Err(invalid("llm.provider/model_id"));
        }
        llm.magpie_native_endpoint()?;
        if !(1..=3).contains(&llm.max_retries)
            || !(0.0..=2.0).contains(&llm.temperature)
            || llm.max_tokens == 0
        {
            return Err(invalid("llm.max_retries/temperature/max_tokens"));
        }
        if !llm.request_timeout_seconds.is_finite()
            || llm.request_timeout_seconds <= 0.0
            || llm.request_timeout_seconds > 900.0
        {
            return Err(invalid("llm.request_timeout_seconds"));
        }
        if llm.max_request_utf8_bytes < 2048 || llm.response_format != "json_object" {
            return Err(invalid("llm 请求限制"));
        }
        if llm
            .thinking_mode
            .as_ref()
            .is_some_and(|value| !["enabled", "disabled"].contains(&value.as_str()))
            || llm
                .thinking_parameter_location
                .as_ref()
                .is_some_and(|value| {
                    !["top_level", "extra_body"].contains(&value.as_str())
                        || llm.thinking_mode.is_none()
                })
        {
            return Err(invalid("llm.thinking_mode/thinking_parameter_location"));
        }
        if llm.context_window_tokens.is_some_and(|value| value < 2048)
            || llm.verified_max_output_tokens == Some(0)
            || !["reduce_once", "stop"].contains(&llm.truncation_policy.as_str())
            || llm.max_strategy_changes > 1
            || llm.invalid_response_retries > 2
        {
            return Err(invalid("llm 容量与截断设置"));
        }
        if let Some(effort) = llm.reasoning_effort.as_deref() {
            if llm.provider != "openai"
                || !["none", "minimal", "low", "medium", "high", "xhigh", "max"].contains(&effort)
                || llm.thinking_mode.is_some()
                || llm.thinking_parameter_location.is_some()
            {
                return Err(invalid("llm.reasoning_effort"));
            }
        }
        if !valid_endpoint_url(&self.endpoint()) {
            return Err(invalid("llm.base_url"));
        }
        let report = &self.report;
        if report.scope_id != DEFAULT_SCOPE_ID
            || report.timezone != DEFAULT_TIMEZONE
            || report.default_target != "previous_calendar_day"
            || report.root_alias.is_empty()
            || report.root_alias.len() > 64
            || !report
                .root_alias
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        {
            return Err(invalid("report"));
        }
        let recovery = &self.recovery;
        if recovery.missed_days_policy != "latest_due_day_with_gap_notice"
            || recovery.run_budget_seconds == 0
            || !recovery.lock_wait_seconds.is_finite()
            || !(0.0..=60.0).contains(&recovery.lock_wait_seconds)
        {
            return Err(invalid("recovery"));
        }
        if self.retention.input_snapshot_days == 0
            || self.retention.terminal_run_days < self.retention.input_snapshot_days
            || self.retention.snapshot_max_mib == 0
        {
            return Err(invalid("retention"));
        }
        self.schedule.due_time()?;
        if self.schedule.task_name.trim().is_empty()
            || self.schedule.task_name.chars().count() > 128
            || self.schedule.restart_count > 10
            || self.schedule.restart_interval_minutes == 0
            || self.schedule.execution_limit_minutes == 0
        {
            return Err(invalid("schedule"));
        }
        crate::scan::config::normalize_scanner_settings(&self.scanner, ReportMode::Daily)
            .map_err(|_| invalid("scanner"))?;
        Ok(())
    }

    pub fn config_check(&self) -> Value {
        json!({"status":"ok", "config_dir":self.config_dir, "timezone":self.report.timezone,
            "local_date":Utc::now().with_timezone(&shanghai()).date_naive(),
            "max_attempts":self.llm.max_retries, "model_limits_verified":self.llm.verified_token_limits().is_ok()})
    }
}
