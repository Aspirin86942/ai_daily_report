use super::{
    personal::step::{FrozenStep, PersonalOutput},
    plan::{PlannedStep, BOUNDED_PLAN_VERSION},
    response,
    transport::{HttpResponse, ModelTransport, TransportFailure},
};
use crate::{
    config::Llm,
    infra::json::{canonical_json, digest},
    snapshots::{ModelSnapshots, SnapshotRef, SnapshotStore},
    store::{CallCompletion, CallReservation, Store},
    ReportError,
};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct StepResult {
    pub output: PersonalOutput,
    pub effective: PlannedStep,
    pub call_id: i64,
    pub reused: bool,
}
pub struct ModelRunner<'a> {
    pub store: &'a Store,
    pub snapshots: &'a SnapshotStore,
    pub transport: &'a dyn ModelTransport,
    pub llm: &'a Llm,
    pub allow_new_calls: bool,
    pub run_id: &'a str,
    pub started_at: DateTime<Utc>,
    pub started: Instant,
    pub deadline: Instant,
}
fn reference(row: &Value, prefix: &str) -> Result<SnapshotRef, ReportError> {
    Ok(SnapshotRef {
        path: row[format!("{prefix}_path")]
            .as_str()
            .ok_or_else(|| ReportError::new("MODEL_CALL_SNAPSHOT_MISSING", "调用快照引用不完整"))?
            .into(),
        sha256: row[format!("{prefix}_sha256")]
            .as_str()
            .ok_or_else(|| ReportError::new("MODEL_CALL_SNAPSHOT_MISSING", "调用快照哈希不完整"))?
            .into(),
    })
}
impl ModelRunner<'_> {
    fn now(&self) -> DateTime<Utc> {
        self.started_at + chrono::Duration::from_std(self.started.elapsed()).unwrap_or_default()
    }
    fn remaining(&self) -> Result<Duration, ReportError> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| ReportError::new("MODEL_RUN_DEADLINE_EXCEEDED", "本次运行时间已用完"))
    }
    fn check_history(
        &self,
        root: &PlannedStep,
        root_sha: &str,
        generation: &str,
    ) -> Result<bool, ReportError> {
        let calls = self
            .store
            .generation_calls(generation, &root.logical_step)?;
        let mut unknown = false;
        for row in calls {
            unknown |= matches!(row["status"].as_str(), Some("unknown" | "reserved"));
            let usage: Value = serde_json::from_str(row["usage_json"].as_str().unwrap_or("{}"))?;
            let audit = request_audit(&usage);
            if audit["model_plan_version"] != root.version || audit["root_plan_sha256"] != root_sha
            {
                return Err(ReportError::new(
                    "MODEL_PLAN_IDENTITY_MISMATCH",
                    "已有步骤对应不同的冻结模型计划",
                ));
            }
            let plan_ref: SnapshotRef = serde_json::from_value(audit["plan_revision"].clone())
                .map_err(|_| {
                    ReportError::new("MODEL_PLAN_IDENTITY_MISMATCH", "冻结模型计划引用缺失")
                })?;
            let prior: PlannedStep = serde_json::from_value(self.snapshots.read(&plan_ref)?)
                .map_err(|_| {
                    ReportError::new("MODEL_PLAN_IDENTITY_MISMATCH", "冻结模型计划无效")
                })?;
            if prior.identity()? != root_sha {
                return Err(ReportError::new(
                    "MODEL_PLAN_IDENTITY_MISMATCH",
                    "模型修订不符合一次缩批规则",
                ));
            }
        }
        Ok(unknown)
    }
    pub fn execute(&self, root: &PlannedStep) -> Result<StepResult, ReportError> {
        let (frozen, bytes) = root.checked(self.llm)?;
        self.execute_frozen(&frozen, bytes)
    }

    fn try_reuse_call(
        &self,
        frozen: &FrozenStep<'_>,
        run: &crate::store::RunRecord,
        identity: &str,
        bytes: &[u8],
    ) -> Result<Option<(PersonalOutput, i64)>, ReportError> {
        let Some(row) = self.store.successful_call(&run.generation_id, identity)? else {
            return Ok(None);
        };
        let prior_run = self.store.get(row["run_id"].as_str().unwrap_or(""))?;
        if prior_run.scope_id != run.scope_id
            || prior_run.target_date != run.target_date
            || prior_run.config_fingerprint != run.config_fingerprint
            || self.snapshots.read_bytes(&reference(&row, "request")?)? != bytes
        {
            return Err(ReportError::new(
                "MODEL_REUSE_IDENTITY_MISMATCH",
                "成功响应的输入身份不一致",
            ));
        }
        let output = response::saved(
            frozen,
            &self.snapshots.read_bytes(&reference(&row, "response")?)?,
        )?;
        Ok(Some((output, row["call_id"].as_i64().unwrap())))
    }

    fn send_request(
        &self,
        snapshots: &ModelSnapshots<'_>,
    ) -> Result<HttpResponse, (ReportError, bool)> {
        let unsent = |error| (error, false);
        self.transport.before_send().map_err(unsent)?;
        let bytes = snapshots.verified_request().map_err(unsent)?;
        self.transport.check_access().map_err(unsent)?;
        let remaining = self.remaining().map_err(unsent)?;
        let timeout = remaining.min(Duration::from_secs_f64(self.llm.request_timeout_seconds));
        self.transport.send(bytes, timeout).map_err(|failure| {
            let unknown = !matches!(
                failure,
                TransportFailure::Configuration | TransportFailure::PermissionDenied
            );
            (
                ReportError::new(failure.code(), "模型通信未取得完整响应"),
                unknown,
            )
        })
    }

    fn send_and_record(
        &self,
        frozen: &FrozenStep<'_>,
        root_sha: &str,
        identity: &str,
        bytes: &[u8],
        plan_bytes: &[u8],
    ) -> Result<(i64, Result<PersonalOutput, ReportError>), ReportError> {
        let step = frozen.plan;
        self.remaining()?;
        if !self.allow_new_calls {
            return Err(ReportError::new(
                "RECOVERY_CONFIG_CHANGED",
                "配置已改变且仍有未完成的模型步骤",
            ));
        }
        step.check_size(self.llm, bytes.len())?;
        self.transport.check_access()?;
        let snapshots = self
            .snapshots
            .stage_model(self.run_id, bytes, plan_bytes, || self.transport.prepare())?;
        let audit = json!({"model_plan_version":step.version,"root_plan_sha256":root_sha,"plan_revision":snapshots.revision,"source_ranges":{},"response_schema_sha256":step.schema_sha256,"prompt_sha256":step.prompt_sha256});
        let call_id = self.store.reserve_call(CallReservation {
            run_id: self.run_id,
            fingerprint: identity,
            logical_step: &step.logical_step,
            request: &snapshots.request,
            job_id: None,
            audit: &audit,
            max_attempts: self.llm.max_retries,
            now: self.now(),
        })?;
        let started = Instant::now();
        let response = self.send_request(&snapshots);
        let mut completion = CallCompletion {
            call_id,
            status: "failed",
            response: None,
            usage: json!({}),
            error_code: None,
            duration_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
            now: self.now(),
        };
        let response = match response {
            Ok(response) => response,
            Err((error, unknown)) => {
                if unknown {
                    completion.status = "unknown";
                }
                completion.error_code = Some(error.code);
                self.store.finish_call(completion)?;
                return Err(error);
            }
        };
        let saved = match snapshots.save_response(&response.body) {
            Ok(saved) => saved,
            Err(error) => {
                completion.status = "unknown";
                completion.error_code = Some("MODEL_RESPONSE_SAVE_FAILED");
                completion.now = self.now();
                let _ = self.store.finish_call(completion);
                return Err(error);
            }
        };
        let (output, usage) = response::received(frozen, &response);
        completion.response = Some(&saved);
        completion.usage = usage;
        completion.error_code = output.as_ref().err().map(|error| error.code);
        if output.is_ok() {
            completion.status = "succeeded";
        }
        completion.now = self.now();
        self.store.finish_call(completion)?;
        Ok((call_id, output))
    }

    fn wait_before_retry(
        &self,
        generation_id: &str,
        logical_step: &str,
        error: ReportError,
    ) -> Result<(), ReportError> {
        let attempts = self
            .store
            .generation_calls(generation_id, logical_step)?
            .len();
        if attempts >= self.llm.max_retries as usize {
            return Err(error);
        }
        let delay = Duration::from_secs(1u64 << attempts.saturating_sub(1).min(2));
        if delay >= self.remaining()? {
            return Err(ReportError::new(
                "MODEL_RUN_DEADLINE_EXCEEDED",
                "剩余时间不足以等待模型重试",
            ));
        }
        std::thread::sleep(delay);
        Ok(())
    }

    fn execute_frozen(
        &self,
        frozen: &FrozenStep<'_>,
        bytes: Vec<u8>,
    ) -> Result<StepResult, ReportError> {
        let step = frozen.plan;
        let run = self.store.get(self.run_id)?;
        let plan_bytes = step.snapshot_bytes()?;
        let root_sha = digest(&plan_bytes);
        let unknown = self.check_history(step, &root_sha, &run.generation_id)?;
        let identity = request_identity(&run, &root_sha, &bytes)?;
        let mut invalid_retries = 0u32;
        let (output, call_id, reused) = loop {
            if let Some((output, call_id)) = self.try_reuse_call(frozen, &run, &identity, &bytes)? {
                break (output, call_id, true);
            }
            if step.version == BOUNDED_PLAN_VERSION && unknown {
                return Err(ReportError::new(
                    "MODEL_CALL_RESULT_UNKNOWN",
                    "同一冻结步骤已有结果未知的调用",
                ));
            }
            let (call_id, output) =
                self.send_and_record(frozen, &root_sha, &identity, &bytes, &plan_bytes)?;
            let error = match output {
                Ok(output) => break (output, call_id, false),
                Err(error) => error,
            };
            if error.code != ReportError::MODEL_RESPONSE_INVALID
                || invalid_retries >= self.llm.invalid_response_retries
            {
                return Err(error);
            }
            invalid_retries += 1;
            self.wait_before_retry(&run.generation_id, &step.logical_step, error)?;
        };
        Ok(StepResult {
            output,
            effective: step.clone(),
            call_id,
            reused,
        })
    }
}
fn request_identity(
    run: &crate::store::RunRecord,
    plan_sha256: &str,
    request: &[u8],
) -> Result<String, ReportError> {
    Ok(digest(&canonical_json(
        &json!({"generation_id":run.generation_id,"config_fingerprint":run.config_fingerprint,"plan_sha256":plan_sha256,"request_sha256":digest(request)}),
    )?))
}

pub fn request_audit(usage: &Value) -> &Value {
    usage
        .get("request_audit")
        .unwrap_or(&usage["reserved_budget"]["request_audit"])
}

/// Keep the validated draft until a separately audited compaction succeeds.
pub fn generate(
    runner: &ModelRunner<'_>,
    plan: &PlannedStep,
) -> Result<PersonalOutput, ReportError> {
    let (frozen, bytes) = plan.checked(runner.llm)?;
    let output = runner.execute_frozen(&frozen, bytes)?.output;
    let Some(cap) = frozen.needs_compaction(&output.items)? else {
        return Ok(output);
    };
    match frozen
        .compaction_step(runner.llm, &output.items)
        .and_then(|compact| runner.execute(&compact))
    {
        Ok(result) => Ok(result.output),
        Err(error) => frozen.reduce_output(output, cap, error),
    }
}
