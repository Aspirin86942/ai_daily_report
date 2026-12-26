use ai_daily_report::{
    config::{AppConfig, Llm},
    evidence::EvidenceRef,
    model::{
        personal::{generate, prepare_detailed_scan, PersonalOutput, SCAN_PROMPT_DETAILED},
        plan::PlannedStep,
        transport::{HttpResponse, ModelTransport, TransportFailure},
        ModelRunner,
    },
    processing_cache::{ProcessingSession, MAX_BYTES},
    reports::{
        data::ReportSource,
        personal::{body_chars, Material, Selection, SelectionSummary},
    },
    snapshots::{canonical_json, digest, SnapshotRef, SnapshotStore},
    store::Store,
    types::RunContext,
    ReportError,
};
use chrono::{TimeZone, Utc};
use daily_parsers::contract::{SourceRange, SourceRangeUnit};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

fn llm() -> Llm {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("config")).unwrap();
    fs::create_dir(dir.path().join("work")).unwrap();
    let settings = json!({"paths":{"work_dir":"work"},"llm":{"model_id":"offline-fixture",
        "temperature":0.2,"max_tokens":4096,"max_request_utf8_bytes":1_000_000,
        "context_window_tokens":1_000_000,"verified_max_output_tokens":65_536,
        "invalid_response_retries":0}});
    fs::write(
        dir.path().join("config/settings.yaml"),
        settings.to_string(),
    )
    .unwrap();
    AppConfig::load_with_env(dir.path(), None, &Default::default())
        .unwrap()
        .llm
}

fn context() -> RunContext {
    let now = Utc.with_ymd_and_hms(2026, 11, 12, 8, 0, 0).unwrap();
    RunContext::new("1".repeat(32), now, now.date_naive(), "a".repeat(64)).unwrap()
}

fn notes(text: &str) -> Material {
    Material {
        source: ReportSource::user(text, context().started_at),
        text: text.into(),
        evidence: vec![],
        priority: 0,
    }
}

fn row(path: &str, number: u64, text: &str) -> Material {
    let mut m = notes(text);
    let raw = digest(path.as_bytes());
    m.source.source_id = format!("src_{}", digest(format!("{path}:{number}").as_bytes()));
    m.source.source_kind = "file".into();
    m.source.relative_path = Some(path.into());
    m.source.content_sha256 = Some(raw.clone());
    m.priority = 1;
    m.evidence.push(EvidenceRef {
        source_id: m.source.source_id.clone(),
        version_id: format!("scan-content:{raw}"),
        extraction_id: format!("scan:{path}"),
        unit_id: format!("row:{number}"),
        side: "current".into(),
        raw_sha256: raw,
        unit_sha256: m.source.excerpt_sha256.clone(),
        quote: text.into(),
        quote_sha256: m.source.excerpt_sha256.clone(),
        unit_char_start: 0,
        input_start: 0,
        input_end: m.source.excerpt_chars,
        ranges: vec![SourceRange::new(
            SourceRangeUnit::SheetRow,
            number,
            number + 1,
            Some("金额".into()),
        )],
    });
    m
}

fn selection(materials: Vec<Material>) -> Selection {
    let files = materials
        .iter()
        .filter_map(|m| m.source.relative_path.as_ref())
        .collect::<BTreeSet<_>>()
        .len() as u64;
    Selection {
        summary: SelectionSummary {
            observed_files: files,
            inspected_files: files,
            selected_files: files,
            selected_chars: materials.iter().map(|m| m.source.excerpt_chars).sum(),
            ..Default::default()
        },
        materials,
        gaps: vec![],
    }
}

fn item(m: &Material, title: &str) -> Value {
    json!({"title":title,"text":m.text,"source_ids":[m.source.source_id],"kind":"progress",
        "statement_kind":if m.source.source_kind=="user_statement" {"user_statement"} else {"observed"}})
}

struct Reply {
    request: Vec<u8>,
    response: Value,
    sent: AtomicUsize,
}

impl ModelTransport for Reply {
    fn send(&self, request: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
        self.sent.fetch_add(1, Ordering::Relaxed);
        assert_eq!(request, self.request);
        Ok(HttpResponse {status: 200, body: serde_json::to_vec(&json!({
            "choices":[{"finish_reason":"stop","message":{"content":self.response.to_string()}}],
            "usage":{"prompt_tokens":1234,"completion_tokens":567}
        })).unwrap()})
    }
}

fn prepared_stores(
    dir: &tempfile::TempDir,
    ctx: &RunContext,
    plan: &PlannedStep,
) -> (Store, SnapshotStore) {
    let snapshots = SnapshotStore::new(dir.path().join("snapshots"), 16 * 1024 * 1024).unwrap();
    (prepare_run(dir, ctx, plan, &snapshots), snapshots)
}

fn prepare_run(
    dir: &tempfile::TempDir,
    ctx: &RunContext,
    plan: &PlannedStep,
    snapshots: &SnapshotStore,
) -> Store {
    let store = Store::open(&dir.path().join("reports.sqlite3"), ctx.started_at).unwrap();
    store
        .create_personal(ctx, "preview", &ctx.run_id, None, ctx.started_at)
        .unwrap();
    let input = snapshots.put(&ctx.run_id, "input", &json!(plan)).unwrap();
    store
        .prepare(&ctx.run_id, &input, &input.sha256, &[], ctx.started_at)
        .unwrap();
    store
}

const RESPONSE_PEAK: u64 = 2 * 1024 * 1024;

struct QuotaRun {
    store: Store,
    snapshots: SnapshotStore,
    session: ProcessingSession,
    context: RunContext,
    _root: tempfile::TempDir,
}

impl QuotaRun {
    fn new(plan: &PlannedStep) -> Self {
        Self::with_control(plan, ai_daily_report::processing_cache::CONTROL_BYTES, 0)
    }

    fn with_control(plan: &PlannedStep, control_bytes: u64, nanos: i64) -> Self {
        let root = tempfile::tempdir().unwrap();
        let context = context();
        let session = ProcessingSession::at(
            &root.path().join(ai_daily_report::types::DAILY_CACHE_DIR),
            context.started_at + chrono::Duration::nanoseconds(nanos),
            Instant::now() + Duration::from_secs(60),
            MAX_BYTES,
            control_bytes,
            Duration::ZERO,
        )
        .unwrap();
        let snapshots = SnapshotStore::with_quota(
            session.snapshots_dir(),
            MAX_BYTES,
            Arc::clone(&session.quota),
        )
        .unwrap();
        Self {
            store: prepare_run(&root, &context, plan, &snapshots),
            snapshots,
            session,
            context,
            _root: root,
        }
    }

    fn runner<'a>(&'a self, llm: &'a Llm, transport: &'a dyn ModelTransport) -> ModelRunner<'a> {
        let started = Instant::now();
        ModelRunner {
            store: &self.store,
            snapshots: &self.snapshots,
            transport,
            llm,
            allow_new_calls: true,
            run_id: &self.context.run_id,
            started_at: self.context.started_at,
            started,
            deadline: started + Duration::from_secs(60),
        }
    }

    fn calls(&self) -> Vec<Value> {
        self.store.calls(&self.context.run_id).unwrap()
    }

    fn leave(&self, bytes: u64) -> ai_daily_report::processing_cache::CacheReservation {
        let quota = &self.session.quota;
        quota
            .reserve(quota.available_bytes().unwrap() - bytes)
            .unwrap()
    }
}

#[test]
fn ledger_holds_response_and_staging_paths_before_dispatch() {
    struct ConcurrentWriter<'a> {
        fixture: &'a QuotaRun,
        reply: Reply,
    }
    impl ModelTransport for ConcurrentWriter<'_> {
        fn send(
            &self,
            request: &[u8],
            timeout: Duration,
        ) -> Result<HttpResponse, TransportFailure> {
            let quota = &self.fixture.session.quota;
            let extra = quota.root.join("other");
            assert_eq!(
                quota.write(&extra, b"data").unwrap_err().code,
                "PROCESSING_CACHE_FULL"
            );
            assert!(!extra.exists());
            self.reply.send(request, timeout)
        }
    }
    let config = llm();
    let full = selection(vec![notes("核对台账")]);
    let plan = prepare_detailed_scan(&config, &context(), &full).unwrap();
    for (nanos, peak) in [(0, 816_u64), (123_456_789, 866)] {
        for limit in [peak - 1, peak] {
            let fixture = QuotaRun::with_control(&plan, limit * 4, nanos);
            let before = fixture.snapshots.total_bytes().unwrap();
            let transport = ConcurrentWriter {
                fixture: &fixture,
                reply: Reply {
                    request: plan.bytes().unwrap(),
                    response: json!({"items":[item(&full.materials[0], "核对")]}),
                    sent: AtomicUsize::new(0),
                },
            };
            let result = fixture.runner(&config, &transport).execute(&plan);
            if limit < peak {
                assert_eq!(result.unwrap_err().code, "PROCESSING_CACHE_FULL");
                assert_eq!(fixture.snapshots.total_bytes().unwrap(), before);
                assert!(fixture.calls().is_empty());
                assert_eq!(transport.reply.sent.load(Ordering::Relaxed), 0);
            } else {
                assert!(!result.unwrap().reused);
                assert_eq!(fixture.calls().len(), 1);
                assert_eq!(transport.reply.sent.load(Ordering::Relaxed), 1);
            }
        }
    }
}

#[test]
fn disk_peak_counts_only_missing_request_and_plan_before_writing_either() {
    let config = llm();
    for (request_saved, plan_saved, large_plan) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (true, true, false),
        (false, false, true),
    ] {
        let mut source = notes("核对中文、换行\n以及反斜线\\");
        if large_plan {
            source.source.coverage_limits["extra"] = json!("x".repeat(1_100_000));
        }
        let full = selection(vec![source]);
        let plan = prepare_detailed_scan(&config, &context(), &full).unwrap();
        let request = plan.bytes().unwrap();
        let revision = canonical_json(&json!(plan)).unwrap();
        let fixture = QuotaRun::new(&plan);
        let snapshots = &fixture.snapshots;
        let id = &fixture.context.run_id;
        let quota = &fixture.session.quota;
        let missing = |saved: bool, kind: &str, bytes: &[u8]| {
            if saved {
                snapshots.put_bytes(id, kind, bytes).unwrap();
                0
            } else {
                bytes.len() as u64
            }
        };
        let request_size = missing(request_saved, "model-request", &request);
        let plan_size = missing(plan_saved, "model-plan", &revision);
        let peak = (2 * request_size)
            .max(request_size + 2 * plan_size)
            .max(request_size + plan_size + RESPONSE_PEAK);
        assert_eq!(plan_size > RESPONSE_PEAK, large_plan);
        let before = snapshots.total_bytes().unwrap();
        let held = fixture.leave(peak);
        let one = quota.reserve(1).unwrap();
        let reply = Reply {
            request,
            response: json!({"items":[item(&full.materials[0], "核对")]}),
            sent: AtomicUsize::new(0),
        };
        let runner = fixture.runner(&config, &reply);
        assert_eq!(
            runner.execute(&plan).unwrap_err().code,
            "PROCESSING_CACHE_FULL"
        );
        assert_eq!(snapshots.total_bytes().unwrap(), before);
        assert_eq!(quota.available_bytes().unwrap(), peak - 1);
        assert!(fixture.calls().is_empty());
        assert_eq!(reply.sent.load(Ordering::Relaxed), 0);
        drop(one);
        let result = runner.execute(&plan).unwrap();
        assert!(!result.reused);
        let call = &fixture.calls()[0];
        assert_eq!(call["request_sha256"], digest(&reply.request));
        let response = fs::metadata(snapshots.root.join(call["response_path"].as_str().unwrap()))
            .unwrap()
            .len();
        assert_eq!(
            snapshots.total_bytes().unwrap(),
            before + request_size + plan_size + response
        );
        assert_eq!(
            quota.available_bytes().unwrap(),
            peak - request_size - plan_size - response
        );
        let _full = fixture.leave(0);
        assert!(runner.execute(&plan).unwrap().reused);
        assert_eq!(reply.sent.load(Ordering::Relaxed), 1);
        assert_eq!(fixture.calls().len(), 1);
        drop(held);
    }
}

fn model_body(item: Value) -> Vec<u8> {
    let content = json!({"schema_version":5,"items":[item]});
    serde_json::to_vec(&json!({
        "choices":[{"finish_reason":"stop","message":{"content":content.to_string()}}]
    }))
    .unwrap()
}

struct Responses {
    bodies: Vec<Vec<u8>>,
    sent: AtomicUsize,
}

impl ModelTransport for Responses {
    fn send(&self, _: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
        let index = self.sent.fetch_add(1, Ordering::Relaxed);
        Ok(HttpResponse {
            status: 200,
            body: self.bodies[index].clone(),
        })
    }
}

#[test]
fn disk_peak_refuses_damaged_inputs_before_reserving_an_attempt() {
    let config = llm();
    let full = selection(vec![notes("原始记录")]);
    let plan = prepare_detailed_scan(&config, &context(), &full).unwrap();
    for (kind, mut bytes) in [
        ("model-request", plan.bytes().unwrap()),
        ("model-plan", canonical_json(&json!(plan)).unwrap()),
    ] {
        let fixture = QuotaRun::new(&plan);
        let reference = fixture
            .snapshots
            .put_bytes(&fixture.context.run_id, kind, &bytes)
            .unwrap();
        let path = fixture.snapshots.root.join(reference.path);
        bytes[0] ^= 1;
        fs::write(&path, &bytes).unwrap();
        let _full = fixture.leave(0);
        let reply = Responses {
            bodies: vec![],
            sent: AtomicUsize::new(0),
        };
        let error = fixture.runner(&config, &reply).execute(&plan).unwrap_err();
        assert_eq!(error.code, "SNAPSHOT_HASH_MISMATCH");
        assert_eq!(fs::read(path).unwrap(), bytes);
        assert!(fixture.calls().is_empty());
        assert_eq!(fixture.session.quota.available_bytes().unwrap(), 0);
    }
}

#[test]
fn disk_peak_revalidates_across_preparation_dispatch_and_response_storage() {
    #[derive(Clone, Copy, PartialEq)]
    enum Change {
        Prepare,
        BeforeSend,
        Response,
    }
    struct Race {
        when: Change,
        path: std::path::PathBuf,
        body: Vec<u8>,
        events: Mutex<Vec<&'static str>>,
    }
    impl Race {
        fn change(&self, when: Change) {
            if self.when == when {
                let mut data = fs::read(&self.path).unwrap();
                data[0] ^= 1;
                fs::write(&self.path, data).unwrap();
            }
        }
    }
    impl ModelTransport for Race {
        fn check_access(&self) -> Result<(), ReportError> {
            self.events.lock().unwrap().push("access");
            Ok(())
        }
        fn prepare(&self) -> Result<(), ReportError> {
            self.events.lock().unwrap().push("prepare");
            self.change(Change::Prepare);
            Ok(())
        }
        fn before_send(&self) -> Result<(), ReportError> {
            self.events.lock().unwrap().push("hook");
            self.change(Change::BeforeSend);
            Ok(())
        }
        fn send(&self, _: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
            self.events.lock().unwrap().push("send");
            self.change(Change::Response);
            Ok(HttpResponse {
                status: 200,
                body: self.body.clone(),
            })
        }
    }
    let config = llm();
    let full = selection(vec![notes("验证不可变快照")]);
    let plan = prepare_detailed_scan(&config, &context(), &full).unwrap();
    let body = model_body(item(&full.materials[0], "核对"));
    for (when, kind, bytes) in [
        (Change::Prepare, "model-request", plan.bytes().unwrap()),
        (
            Change::BeforeSend,
            "model-plan",
            canonical_json(&json!(plan)).unwrap(),
        ),
        (Change::Response, "model-response", body.clone()),
    ] {
        let fixture = QuotaRun::new(&plan);
        let reference = fixture
            .snapshots
            .put_bytes(&fixture.context.run_id, kind, &bytes)
            .unwrap();
        let race = Race {
            when,
            path: fixture.snapshots.root.join(&reference.path),
            body: body.clone(),
            events: Mutex::default(),
        };
        let result = fixture.runner(&config, &race).execute(&plan);
        assert_eq!(result.unwrap_err().code, "SNAPSHOT_HASH_MISMATCH");
        assert_ne!(fs::read(&race.path).unwrap(), bytes);
        let events = race.events.into_inner().unwrap();
        let calls = fixture.calls();
        match when {
            Change::Prepare => {
                assert_eq!(events, ["access", "prepare"]);
                assert!(calls.is_empty());
            }
            Change::BeforeSend => {
                assert_eq!(events, ["access", "prepare", "hook"]);
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0]["status"], "failed");
                assert_eq!(calls[0]["error_code"], "SNAPSHOT_HASH_MISMATCH");
            }
            Change::Response => {
                assert_eq!(events, ["access", "prepare", "hook", "access", "send"]);
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0]["status"], "unknown");
                assert_eq!(calls[0]["error_code"], "MODEL_RESPONSE_SAVE_FAILED");
            }
        }
        let quota = &fixture.session.quota;
        assert_eq!(
            quota.used_bytes().unwrap() + quota.available_bytes().unwrap(),
            MAX_BYTES
        );
    }
}

#[test]
fn dispatch_rechecks_remaining_time_after_the_last_access_check() {
    struct SlowAccess {
        deadline: Instant,
        checks: AtomicUsize,
    }
    impl ModelTransport for SlowAccess {
        fn check_access(&self) -> Result<(), ReportError> {
            if self.checks.fetch_add(1, Ordering::Relaxed) == 1 {
                std::thread::sleep(self.deadline.saturating_duration_since(Instant::now()));
            }
            Ok(())
        }
        fn send(&self, _: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
            panic!("deadline elapsed during the final permission check")
        }
    }
    let config = llm();
    let full = selection(vec![notes("发送前复核")]);
    let plan = prepare_detailed_scan(&config, &context(), &full).unwrap();
    let fixture = QuotaRun::new(&plan);
    let transport = SlowAccess {
        deadline: Instant::now() + Duration::from_secs(2),
        checks: AtomicUsize::new(0),
    };
    let mut runner = fixture.runner(&config, &transport);
    runner.deadline = transport.deadline;
    let error = runner.execute(&plan).unwrap_err();
    assert_eq!(error.code, "MODEL_RUN_DEADLINE_EXCEEDED");
    assert_eq!(transport.checks.load(Ordering::Relaxed), 2);
    let calls = fixture.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["status"], "failed");
    assert_eq!(calls[0]["error_code"], error.code);
    assert!(calls[0]["response_path"].is_null());
}

#[test]
fn disk_peak_holds_response_capacity_during_send_and_charges_only_new_bytes() {
    struct FullResponse<'a> {
        body: &'a [u8],
        session: &'a ProcessingSession,
    }
    impl ModelTransport for FullResponse<'_> {
        fn send(&self, _: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
            assert_eq!(self.session.quota.available_bytes().unwrap(), 0);
            assert!(self.session.quota.reserve(1).is_err());
            Ok(HttpResponse {
                status: 200,
                body: self.body.to_vec(),
            })
        }
    }
    let config = llm();
    let full = selection(vec![notes("完整响应")]);
    let plan = prepare_detailed_scan(&config, &context(), &full).unwrap();
    let mut body = model_body(item(&full.materials[0], "响应"));
    body.resize(1024 * 1024, b' ');
    for cached in [false, true] {
        let fixture = QuotaRun::new(&plan);
        let id = &fixture.context.run_id;
        if cached {
            fixture
                .snapshots
                .put_bytes(id, "model-response", &body)
                .unwrap();
        }
        let size = plan.bytes().unwrap().len() + canonical_json(&json!(plan)).unwrap().len();
        let _held = fixture.leave(RESPONSE_PEAK + size as u64);
        let reply = FullResponse {
            body: &body,
            session: &fixture.session,
        };
        fixture.runner(&config, &reply).execute(&plan).unwrap();
        assert_eq!(fixture.calls()[0]["response_sha256"], digest(&body));
        let charge = if cached { 0 } else { body.len() as u64 };
        assert_eq!(
            fixture.session.quota.available_bytes().unwrap(),
            RESPONSE_PEAK - charge
        );
    }
}

#[test]
fn failed_responses_keep_usage_evidence_and_the_reserved_audit() {
    struct Service(u16, &'static [u8]);
    impl ModelTransport for Service {
        fn send(&self, _: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
            Ok(HttpResponse {
                status: self.0,
                body: self.1.to_vec(),
            })
        }
    }
    let config = llm();
    let full = selection(vec![row("a.xlsx", 1, "复核")]);
    let failures = [
        (
            429,
            br#"{"error":{"type":"insufficient_quota"},"usage":{"total_tokens":7,"request_audit":"forged"}}"#.as_slice(),
            "MODEL_QUOTA_EXHAUSTED",
            Some(7),
        ),
        (
            429,
            br#"{"error":{"code":"PRIVATE-CODE","type":"INSUFFICIENT_QUOTA","message":"PRIVATE-BODY"},"usage":{"total_tokens":3}}"#,
            "MODEL_QUOTA_EXHAUSTED",
            Some(3),
        ),
        (
            429,
            br#"{"code":"PRIVATE-ROOT","message":"no\n credits   remaining: PRIVATE-NOTE"}"#,
            "MODEL_QUOTA_EXHAUSTED",
            None,
        ),
        (
            401,
            br#"{"error":{"message":"Invalid API key: PRIVATE-KEY","code":"invalid_api_key_PRIVATE"}}"#,
            "MODEL_AUTH_FAILED",
            None,
        ),
        (
            403,
            br#"{"error":{"type":"PRIVATE-TYPE"}}"#,
            "MODEL_AUTH_FAILED",
            None,
        ),
        (
            500,
            br#"{"error":{"code":"rate_limit_exceeded","message":"PRIVATE-INPUT"}}"#,
            "MODEL_HTTP_ERROR",
            None,
        ),
        (
            200,
            br#"{"choices":[{"finish_reason":"length"}],"usage":{"total_tokens":8}}"#,
            "MODEL_OUTPUT_TRUNCATED",
            Some(8),
        ),
        (
            200,
            br#"{"choices":[{"finish_reason":"stop","message":{"refusal":"no"}}],"usage":{"total_tokens":9}}"#,
            "MODEL_RESPONSE_INVALID",
            Some(9),
        ),
        (
            200,
            br#"{"choices":[],"usage":{"total_tokens":10}}"#,
            "MODEL_RESPONSE_INVALID",
            Some(10),
        ),
        (
            200,
            br#"{"choices":[],"usage":[{"total_tokens":42}]}"#,
            "MODEL_RESPONSE_INVALID",
            None,
        ),
        (
            401,
            b"not-json",
            "MODEL_AUTH_FAILED",
            None,
        ),
        (
            200,
            b"\xff",
            "MODEL_RESPONSE_INVALID",
            None,
        ),
    ];
    for plan in [
        prepare_detailed_scan(&config, &context(), &full).unwrap(),
        bounded_plan(&config, &full),
    ] {
        for &(status, body, code, tokens) in &failures {
            let fixture = QuotaRun::new(&plan);
            let service = Service(status, body);
            let error = fixture
                .runner(&config, &service)
                .execute(&plan)
                .unwrap_err();
            assert_eq!(error.code, code);
            // CLI 与调度日志都使用此对象。摘要不能转发上游任意字段，原始响应仍须独立留证。
            let diagnostic = error.as_json();
            assert_eq!(diagnostic["retryable"], false);
            assert!(!diagnostic.to_string().contains("PRIVATE-"));
            if status >= 400 {
                assert!(error
                    .message
                    .starts_with(&format!("模型服务返回 HTTP {status}")));
            }
            let calls = fixture.calls();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0]["status"], "failed");
            assert_eq!(calls[0]["error_code"], code);
            assert_eq!(calls[0]["response_sha256"], digest(body));
            let usage: Value =
                serde_json::from_str(calls[0]["usage_json"].as_str().unwrap()).unwrap();
            assert_eq!(usage["total_tokens"], json!(tokens));
            assert_eq!(usage["request_audit"]["model_plan_version"], plan.version);
            if tokens.is_none() {
                assert_eq!(usage.as_object().unwrap().len(), 2);
                assert!(usage.get("job_id").is_some());
            }
        }
    }
}

#[test]
fn historical_wire_numbers_do_not_change_the_usage_decoder_on_replay() {
    let config = llm();
    let full = selection(vec![row("a.xlsx", 1, "复核")]);
    for plan in [
        prepare_detailed_scan(&config, &context(), &full).unwrap(),
        bounded_plan(&config, &full),
    ] {
        let fixture = QuotaRun::new(&plan);
        // 历史响应支持冻结的大指数。普通用量 JSON 无法解码整包时仍不采纳其中字段。
        let body = br#"{"other":1e400,"usage":{"total_tokens":17},"choices":[{"finish_reason":"stop","message":{"content":"{\"items\":[]}"}}]}"#;
        let replies = Responses {
            bodies: vec![body.to_vec()],
            sent: AtomicUsize::new(0),
        };
        let runner = fixture.runner(&config, &replies);
        if plan.version == 7 {
            assert!(!runner.execute(&plan).unwrap().reused);
            assert!(runner.execute(&plan).unwrap().reused);
        } else {
            assert_eq!(
                runner.execute(&plan).unwrap_err().code,
                "MODEL_RESPONSE_INVALID"
            );
        }
        assert_eq!(replies.sent.load(Ordering::Relaxed), 1);
        let calls = fixture.calls();
        assert_eq!(calls.len(), 1);
        let usage: Value = serde_json::from_str(calls[0]["usage_json"].as_str().unwrap()).unwrap();
        assert!(usage.get("total_tokens").is_none());
        assert_eq!(calls[0]["response_sha256"], digest(body));
        assert_eq!(
            calls[0]["status"],
            if plan.version == 7 {
                "succeeded"
            } else {
                "failed"
            }
        );
    }
}

#[test]
fn disk_peak_retries_charge_only_the_response_after_a_recorded_invalid_reply() {
    let mut config = llm();
    config.max_retries = 2;
    config.invalid_response_retries = 1;
    let full = selection(vec![notes("还需核对")]);
    let plan = prepare_detailed_scan(&config, &context(), &full).unwrap();
    let request = plan.bytes().unwrap();
    let revision = canonical_json(&json!(plan)).unwrap();
    let invalid = b"{}".to_vec();
    let first = (request.len() + revision.len() + invalid.len()) as u64;
    for shortage in [1, 0] {
        let fixture = QuotaRun::new(&plan);
        let _held = fixture.leave(first + RESPONSE_PEAK - shortage);
        let transport = Responses {
            bodies: vec![
                invalid.clone(),
                model_body(item(&full.materials[0], "复核")),
            ],
            sent: AtomicUsize::new(0),
        };
        let result = fixture.runner(&config, &transport).execute(&plan);
        let calls = fixture.calls();
        assert_eq!(calls[0]["error_code"], "MODEL_RESPONSE_INVALID");
        assert_eq!(calls[0]["response_sha256"], digest(&invalid));
        assert_eq!(transport.sent.load(Ordering::Relaxed), calls.len());
        if shortage == 1 {
            assert_eq!(result.unwrap_err().code, "PROCESSING_CACHE_FULL");
            assert_eq!(calls.len(), 1);
            assert_eq!(
                fixture.session.quota.available_bytes().unwrap(),
                RESPONSE_PEAK - 1
            );
        } else {
            assert!(!result.unwrap().reused);
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0]["request_path"], calls[1]["request_path"]);
            assert_eq!(calls[1]["status"], "succeeded");
            assert_eq!(calls[1]["attempt"], 2);
        }
    }
}

#[test]
fn disk_peak_compaction_uses_the_child_request_and_revision_after_replay() {
    let config = llm();
    let plan: PlannedStep =
        serde_json::from_str(include_str!("fixtures/retired/plan-v6-budget.json")).unwrap();
    let replies = || {
        let draft = item(&notes(&"进度待确认。".repeat(300)), "进度");
        let mut short = item(&notes("进度待确认。"), "进度");
        short["item_id"] = json!(1);
        Responses {
            bodies: vec![model_body(draft), model_body(short)],
            sent: AtomicUsize::new(0),
        }
    };
    let control = QuotaRun::new(&plan);
    generate(&control.runner(&config, &replies()), &plan).unwrap();
    let calls = control.calls();
    assert_eq!(calls.len(), 2);
    let usage: Value = serde_json::from_str(calls[1]["usage_json"].as_str().unwrap()).unwrap();
    let revision: SnapshotRef =
        serde_json::from_value(usage["request_audit"]["plan_revision"].clone()).unwrap();
    let child_plan = control.snapshots.read_bytes(&revision).unwrap();
    let child_request = fs::read(
        control
            .snapshots
            .root
            .join(calls[1]["request_path"].as_str().unwrap()),
    )
    .unwrap();
    assert!(child_request.len() > plan.bytes().unwrap().len());
    assert_eq!(calls[1]["logical_step"], "personal_summary.compact");
    let fixture = QuotaRun::new(&plan);
    let transport = replies();
    let runner = fixture.runner(&config, &transport);
    runner.execute(&plan).unwrap();
    let before = fixture.snapshots.total_bytes().unwrap();
    let _held = fixture.leave(RESPONSE_PEAK + (child_request.len() + child_plan.len()) as u64);
    let one = fixture.session.quota.reserve(1).unwrap();
    assert_eq!(
        generate(&runner, &plan).unwrap_err().code,
        "PROCESSING_CACHE_FULL"
    );
    assert_eq!(fixture.snapshots.total_bytes().unwrap(), before);
    assert_eq!(fixture.calls().len(), 1);
    assert_eq!(transport.sent.load(Ordering::Relaxed), 1);
    drop(one);
    assert_eq!(
        generate(&runner, &plan).unwrap().items[0].text,
        "进度待确认。"
    );
    let saved = fixture.calls();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[1]["request_sha256"], digest(&child_request));
    assert_eq!(fixture.snapshots.read_bytes(&revision).unwrap(), child_plan);
    let _full = fixture.leave(0);
    assert_eq!(
        generate(&runner, &plan).unwrap().items[0].text,
        "进度待确认。"
    );
    assert_eq!(fixture.calls(), saved);
    assert_eq!(transport.sent.load(Ordering::Relaxed), 2);
}

fn execute(
    llm: &Llm,
    plan: &PlannedStep,
    response: Value,
) -> (Result<PersonalOutput, ReportError>, Value) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context();
    let (store, snapshots) = prepared_stores(&dir, &ctx, plan);
    let reply = Reply {
        request: plan.bytes().unwrap(),
        response,
        sent: AtomicUsize::new(0),
    };
    let started = Instant::now();
    let runner = ModelRunner {
        store: &store,
        snapshots: &snapshots,
        transport: &reply,
        llm,
        allow_new_calls: true,
        run_id: &ctx.run_id,
        started_at: ctx.started_at,
        started,
        deadline: started + Duration::from_secs(60),
    };
    let result = generate(&runner, plan);
    if let Ok(output) = &result {
        let replay = ModelRunner {
            allow_new_calls: false,
            ..runner
        }
        .execute(plan)
        .unwrap();
        assert!(replay.reused);
        assert_eq!(json!(replay.output.items), json!(output.items));
    }
    let mut calls = store.calls(&ctx.run_id).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(reply.sent.load(Ordering::Relaxed), 1);
    (result, calls.pop().unwrap())
}

fn bounded_plan(config: &Llm, full: &Selection) -> PlannedStep {
    use ai_daily_report::reports::personal::SCAN_TEMPLATE_V7;
    let mut plan = prepare_detailed_scan(config, &context(), full).unwrap();
    let ids: Vec<_> = full.materials.iter().map(|m| &m.source.source_id).collect();
    let labels: std::collections::BTreeMap<_, _> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| (id, format!("S{:03}", i + 1)))
        .collect();
    let system = plan.request["messages"][0]["content"].as_str().unwrap();
    plan.version = 8;
    plan.target["summary_prompt_version"] = json!(9);
    plan.target["publication"] = json!({
        "prompts":{"summary":system.rsplit_once('\n').unwrap().0,"compaction":"合成测试"},
        "template":SCAN_TEMPLATE_V7,"max_chars":1500,"labels":labels,
        "evidence_link":format!("attachments/{}.{}.md",context().target_date,"0".repeat(64))
    });
    let content = &mut plan.request["messages"][1]["content"];
    let mut input: Value = serde_json::from_str(content.as_str().unwrap()).unwrap();
    input["max_chars"] = json!(1500);
    *content = json!(String::from_utf8(canonical_json(&input).unwrap()).unwrap());
    plan.validate(config).unwrap();
    plan
}

#[test]
fn compaction_failure_keeps_a_complete_peer_without_dropping_next_steps() {
    let config = llm();
    let full = selection((1..=16).map(|n| row("a.xlsx", n, "合计")).collect());
    let plan = bounded_plan(&config, &full);
    let ids: Vec<_> = full.materials.iter().map(|m| &m.source.source_id).collect();
    let mut long = item(&full.materials[0], "多引用");
    long["source_ids"] = json!(ids);
    let short = item(&full.materials[0], "单引用");
    let mut next = long.clone();
    next["kind"] = json!("next_step");
    let mut wordy = short.clone();
    wordy["text"] = json!("长".repeat(1501));
    for (protected, items) in [
        (false, json!([long, short])),
        (false, json!([short, long])),
        (false, json!([wordy, short])),
        (true, json!([next, short])),
    ] {
        let fixture = QuotaRun::new(&plan);
        let message = json!({"schema_version":5,"items":items}).to_string();
        let draft = serde_json::to_vec(
            &json!({"choices":[{"finish_reason":"stop","message":{"content":message}}]}),
        )
        .unwrap();
        let replies = Responses {
            bodies: vec![draft, b"{}".to_vec()],
            sent: AtomicUsize::new(0),
        };
        let output = generate(&fixture.runner(&config, &replies), &plan);
        assert_eq!(replies.sent.load(Ordering::Relaxed), 2);
        if protected {
            assert_eq!(output.unwrap_err().code, "PERSONAL_REPORT_BODY_TOO_LONG");
        } else {
            let ok = output.unwrap();
            assert_eq!(ok.items.len(), 1);
            assert_eq!(ok.items[0].title, "单引用");
            assert_eq!(ok.omitted, 1);
            assert!(ok.compaction_error.is_some());
        }
    }
}

#[test]
fn file_and_user_budgets_do_not_borrow_unused_characters() {
    use ai_daily_report::reports::personal::{MAX_FILE_CHARS, MAX_USER_CHARS};
    let file = row("a.xlsx", 1, &"🦀".repeat(MAX_FILE_CHARS));
    let exact = selection(vec![file.clone(), notes(&"中".repeat(MAX_USER_CHARS))]);
    exact.validate().unwrap();
    let full = selection(vec![file, row("b.xlsx", 1, "多")]);
    full.validate().unwrap();
    assert_eq!(
        prepare_detailed_scan(&llm(), &context(), &full)
            .unwrap_err()
            .code,
        "PERSONAL_REPORT_INVALID"
    );
    let user = selection(vec![notes(&"🦀".repeat(MAX_USER_CHARS + 1))]);
    assert_eq!(user.validate().unwrap_err().code, "USER_INPUT_TOO_LARGE");
}

#[test]
fn single_and_joined_quotes_bind_the_exact_text_hash_and_unicode_offsets() {
    let mut single = row("a.xlsx", 1, "待确认🦀");
    let summary = &mut single.evidence[0];
    summary.quote_sha256 = digest(b"wrong");
    summary.unit_sha256 = summary.quote_sha256.clone();
    assert_eq!(
        selection(vec![single]).validate().unwrap_err().message,
        "原文引用的位置或指纹不一致"
    );
    let mut joined = row("a.xlsx", 1, "待确认🦀\n\n第二项");
    let quote = |text: &str, start: usize| {
        let mut part = joined.evidence[0].clone();
        part.quote = text.into();
        part.quote_sha256 = digest(text.as_bytes());
        part.unit_sha256 = part.quote_sha256.clone();
        part.input_start = start;
        part.input_end = start + text.chars().count();
        part
    };
    joined.evidence = vec![quote("待确认🦀", 0), quote("第二项", 6)];
    let full = selection(vec![joined]);
    full.validate().unwrap();
    let report = ai_daily_report::reports::personal::PersonalReport::from_selection(
        &context(),
        "work",
        &full,
    );
    report.validate().unwrap();
    for failure in ["offset", "hash", "text"] {
        let mut bad = full.clone();
        let part = &mut bad.materials[0].evidence[1];
        match failure {
            "offset" => part.input_end = usize::MAX,
            "hash" => {
                part.quote_sha256 = digest(b"wrong");
                part.unit_sha256 = part.quote_sha256.clone();
            }
            _ => part.quote = "第三项".into(),
        }
        let error = bad.validate().unwrap_err();
        assert_eq!(error.code, "PERSONAL_REPORT_INVALID");
        assert_eq!(
            error.message,
            if failure == "text" {
                "来源缺少独立依据"
            } else {
                "原文引用的位置或指纹不一致"
            }
        );
        let report = ai_daily_report::reports::personal::PersonalReport::from_selection(
            &context(),
            "work",
            &bad,
        );
        assert_eq!(
            report.validate().unwrap_err().code,
            "PERSONAL_REPORT_INVALID"
        );
    }
}

#[test]
fn empty_local_inventory_retains_its_frozen_audit_but_sends_no_sources() {
    let mut llm = llm();
    let mut empty = Selection::default();
    empty.summary.observed_files = 10;
    empty.summary.omit("budget", "不发送.xlsx");
    empty
        .gaps
        .push(ai_daily_report::reports::data::CoverageGap::new(
            "MISSING",
            "scan",
            None,
            "仅限本地",
        ));
    let blank = prepare_detailed_scan(&llm, &context(), &Selection::default()).unwrap();
    let expected = blank.bytes().unwrap();
    llm.max_request_utf8_bytes = expected.len();
    let plan = prepare_detailed_scan(&llm, &context(), &empty).unwrap();
    assert_eq!(plan.bytes().unwrap(), expected);
    assert_eq!(plan.target["selection"], json!(empty));
    plan.validate(&llm).unwrap();
    llm.max_request_utf8_bytes -= 1;
    assert_eq!(
        prepare_detailed_scan(&llm, &context(), &empty)
            .unwrap_err()
            .code,
        "MODEL_REQUEST_TOO_LARGE"
    );
}

#[test]
fn omission_counts_and_path_samples_do_not_conflate_permissions_and_coverage() {
    for reason in [
        "budget",
        "read_failed",
        "office_content_missing",
        "ocr_budget",
        "file_size_policy",
        "comparison_unavailable",
        "no_usable_text",
    ] {
        let mut summary = SelectionSummary::default();
        summary.omissions.insert(reason.into(), 0);
        assert!(!summary.partial(), "{reason}");
        summary.omit(reason, "甲.xlsx");
        assert!(summary.partial(), "{reason}");
    }
    let mut summary = SelectionSummary::default();
    summary.omit("out_of_scope", "甲.xlsx");
    summary.omit("historical_label", "甲.xlsx");
    for i in 0..12 {
        summary.omit("out_of_scope", &format!("{i}.xlsx"));
    }
    assert!(!summary.partial());
    assert_eq!(summary.omissions["out_of_scope"], 13);
    assert_eq!(summary.omissions["historical_label"], 1);
    assert_eq!(summary.omitted_paths.len(), 10);
    assert_eq!(summary.omitted_paths[0], "甲.xlsx");
    assert_eq!(summary.omitted_paths[9], "8.xlsx");
    let saved = serde_json::to_vec(&summary).unwrap();
    let mut summary: SelectionSummary = serde_json::from_slice(&saved).unwrap();
    assert_eq!(serde_json::to_vec(&summary).unwrap(), saved);
    assert!(!summary.partial());
    summary.incomplete_inventory = true;
    assert!(summary.partial());
}

#[test]
fn budget_omission_count_reaches_the_limit_without_wrapping_the_audit() {
    let mut llm = llm();
    let first = row("a.xlsx", 1, "合计");
    let one = selection(vec![first.clone()]);
    llm.max_request_utf8_bytes = prepare_detailed_scan(&llm, &context(), &one)
        .unwrap()
        .bytes()
        .unwrap()
        .len();
    let mut full = selection(vec![first, row("b.xlsx", 1, "合计")]);
    full.summary.omissions.insert("budget".into(), u64::MAX - 1);
    let plan = prepare_detailed_scan(&llm, &context(), &full).unwrap();
    assert_eq!(
        plan.target["selection"]["summary"]["omissions"]["budget"],
        u64::MAX
    );
    plan.validate(&llm).unwrap();
    full.summary.omissions.insert("budget".into(), u64::MAX);
    let error = prepare_detailed_scan(&llm, &context(), &full).unwrap_err();
    assert_eq!(error.code, "PERSONAL_REPORT_INVALID");
    assert_eq!(error.message, "预算省略材料计数超出范围");
    assert_eq!(full.summary.omissions["budget"], u64::MAX);
    llm.max_request_utf8_bytes *= 2;
    prepare_detailed_scan(&llm, &context(), &full).unwrap();
}

#[test]
fn small_request_must_not_exclude_user_notes_to_make_room_for_files() {
    let mut config = llm();
    let file = row("a.xlsx", 1, "金额待复核");
    config.max_request_utf8_bytes =
        prepare_detailed_scan(&config, &context(), &selection(vec![file.clone()]))
            .unwrap()
            .bytes()
            .unwrap()
            .len();
    let full = selection(vec![file, notes(&"补".repeat(2_000))]);
    assert_eq!(
        prepare_detailed_scan(&config, &context(), &full)
            .unwrap_err()
            .code,
        "MODEL_REQUEST_TOO_LARGE"
    );
    assert_eq!(full.user_notes().chars().count(), 2_000);
}

#[test]
fn detailed_request_keeps_absent_null_and_extended_context_distinct() {
    for metadata in [
        json!({}),
        json!({"context":null}),
        json!({"context":[]}),
        json!({"context":[{"text":"日期","extra":{"code":3}}]}),
    ] {
        let mut source = row("a.xlsx", 2, "记录");
        source.source.coverage_limits["personal"] = metadata.clone();
        let full = selection(vec![source]);
        let plan = prepare_detailed_scan(&llm(), &context(), &full).unwrap();
        let body = plan.request["messages"][1]["content"].as_str().unwrap();
        let sent: Value = serde_json::from_str(body).unwrap();
        assert_eq!(sent["sources"].as_array().unwrap().len(), 1);
        assert_eq!(sent["sources"][0].get("context"), metadata.get("context"));
    }
}

#[test]
fn narrow_byte_and_context_limits_rotate_whole_blocks_and_charge_header_context() {
    let mut llm = llm();
    llm.provider = "openai".into();
    llm.reasoning_effort = Some("medium".into());
    llm.verified_max_output_tokens = Some(2048);
    let mut a = row("a.xlsx", 2, "报价 \"A\"：\n12.5 🦀\\箱");
    let header = json!([{"text":"预算（万元）\nA\\B", "ranges":a.evidence[0].ranges}]);
    a.source.coverage_limits["personal"] = json!({"context":header,"absolute_path":"LOCAL_ONLY"});
    let b = row("b.xlsx", 2, "相同预算按元记录。");
    let c = row("c.xlsx", 2, "附条件核准。");
    let note = notes("金额待复核。");
    let expected = selection(vec![a.clone(), b.clone(), c.clone(), note.clone()]);
    let wire_len = |s: &Selection| {
        prepare_detailed_scan(&llm, &context(), s)
            .unwrap()
            .bytes()
            .unwrap()
            .len()
    };
    let exact = wire_len(&expected);
    let single = wire_len(&selection(vec![row("a.xlsx", 1, "1"), note.clone()]));
    let large = row("a.xlsx", 1, &"1".repeat(exact - single - 16));
    let nearly_full = wire_len(&selection(vec![large.clone(), note.clone()]));
    assert!((exact - 32..=exact).contains(&nearly_full));
    let mut huge_header = row("b.xlsx", 1, "单位见表头");
    huge_header.source.coverage_limits["personal"] = json!({"context":[{
        "text":"表头\t\\\"".repeat(5000),"ranges":huge_header.evidence[0].ranges}]});
    let full = selection(vec![
        large,
        a,
        row("a.xlsx", 3, "另一行"),
        huge_header,
        b,
        c,
        note,
    ]);
    let original = json!(full);
    for context_limited in [false, true] {
        let mut narrow = llm.clone();
        if context_limited {
            narrow.context_window_tokens = Some(exact as u64 + 1024 + 2048);
        } else {
            narrow.max_request_utf8_bytes = exact;
        }
        let plan = prepare_detailed_scan(&narrow, &context(), &full).unwrap();
        plan.validate(&narrow).unwrap();
        assert_eq!(plan.bytes().unwrap().len(), exact);
        assert_eq!(plan.request["max_completion_tokens"], 2048);
        let sent: Selection = serde_json::from_value(plan.target["selection"].clone()).unwrap();
        sent.validate().unwrap();
        assert_eq!(json!(sent.materials), json!(expected.materials));
        assert_eq!(sent.summary.selected_files, 3);
        assert_eq!(sent.summary.selected_chars, expected.summary.selected_chars);
        assert_eq!(sent.summary.omissions["budget"], 3);
        let source_ids: BTreeSet<_> = plan.source_map.as_object().unwrap().keys().collect();
        assert_eq!(
            source_ids,
            sent.materials.iter().map(|m| &m.source.source_id).collect()
        );
        let content = plan.request["messages"][1]["content"].as_str().unwrap();
        assert!(!content.contains("LOCAL_ONLY"));
        let sources = &serde_json::from_str::<Value>(content).unwrap()["sources"];
        assert_eq!(sources[0]["context"], header);
        assert_eq!(sources[0]["text"], expected.materials[0].text);
        assert!(sources[1].get("context").is_none());
        narrow.max_request_utf8_bytes = exact - 1;
        let smaller = prepare_detailed_scan(&narrow, &context(), &full).unwrap();
        assert!(smaller.bytes().unwrap().len() < exact);
        let smaller_map = smaller.source_map.as_object().unwrap();
        assert!(smaller_map.contains_key("user_input"));
        assert_ne!(smaller_map.keys().collect::<BTreeSet<_>>(), source_ids);
        assert_eq!(smaller.target["selection"]["summary"]["selected_files"], 3);
    }
    assert_eq!(json!(full), original);
}

#[test]
fn thousands_of_blocks_share_a_single_request_across_files() {
    let mut llm = llm();
    let full = selection(
        (0..32)
            .flat_map(|file| {
                let path = format!("budget-{file:02}.xlsx");
                (1..=64).map(move |number| row(&path, number, "金额仍待审批"))
            })
            .collect(),
    );
    let one_per_file = selection(full.materials.iter().step_by(64).cloned().collect());
    llm.max_request_utf8_bytes = prepare_detailed_scan(&llm, &context(), &one_per_file)
        .unwrap()
        .bytes()
        .unwrap()
        .len();
    let plan = prepare_detailed_scan(&llm, &context(), &full).unwrap();
    assert_eq!(plan.source_map.as_object().unwrap().len(), 32);
    let sent: Selection = serde_json::from_value(plan.target["selection"].clone()).unwrap();
    assert_eq!(json!(sent.materials), json!(one_per_file.materials));
    assert_eq!(sent.summary.omissions["budget"], 2016);
    assert_eq!(full.materials.len(), 2048);
}

#[test]
fn eight_detailed_items_over_the_legacy_body_and_wire_limits_survive_one_call_and_replay() {
    let mut llm = llm();
    llm.max_tokens = 65_536;
    let full = selection(
        (1..=8)
            .map(|i| {
                row(
                    "明细.xlsx",
                    i,
                    &format!("第 {i} 项。{}", "逐项核实金额及单位。".repeat(650)),
                )
            })
            .collect(),
    );
    let plan = prepare_detailed_scan(&llm, &context(), &full).unwrap();
    assert_eq!(plan.version, 7);
    assert_eq!(plan.target["summary_prompt_version"], 8);
    assert_eq!(plan.prompt_sha256, digest(SCAN_PROMPT_DETAILED.as_bytes()));
    let prompt = plan.request["messages"][0]["content"].as_str().unwrap();
    assert!(prompt.contains("每日一次扫描") && prompt.contains("事项详述"));
    let items: Vec<_> = full
        .materials
        .iter()
        .enumerate()
        .map(|(i, m)| item(m, &format!("第 {} 笔金额已核实", i + 1)))
        .collect();
    let response = json!({"schema_version":5,"items":items});
    assert!(response.to_string().len() > 128 * 1024);
    let (output, call) = execute(&llm, &plan, response);
    let output = output.unwrap();
    assert_eq!(json!(output.items), json!(items));
    assert!(body_chars(&output.items) > 1500);
    assert_eq!(output.omitted, 0);
    assert!(output.compaction_error.is_none());
    assert_eq!(call["status"], "succeeded");
    let usage: Value = serde_json::from_str(call["usage_json"].as_str().unwrap()).unwrap();
    assert_eq!(usage["prompt_tokens"], 1234);
    assert_eq!(usage["completion_tokens"], 567);
}

#[test]
fn response_schema_defaults_only_when_absent() {
    let config = llm();
    let full = selection(vec![row("金额.xlsx", 1, "核对单价")]);
    let plan = prepare_detailed_scan(&config, &context(), &full).unwrap();
    let valid = json!({"items":[item(&full.materials[0], "单价复核")]});
    for tag in [None, Some(json!(5)), Some(json!(6)), Some(Value::Null)] {
        let mut response = valid.clone();
        if let Some(value) = &tag {
            response["schema_version"] = value.clone();
        }
        let (result, _) = execute(&config, &plan, response);
        if tag.is_none() || tag == Some(json!(5)) {
            assert_eq!(json!(result.unwrap().items), valid["items"]);
        } else {
            assert_eq!(result.unwrap_err().code, "MODEL_RESPONSE_INVALID");
        }
    }
}

#[test]
fn omitted_real_ids_and_invented_ids_cannot_support_a_detailed_item() {
    let mut llm = llm();
    let small = row("a.xlsx", 1, "目标日期待定");
    let huge = row("b.xlsx", 1, &"金额".repeat(5000));
    llm.max_request_utf8_bytes =
        prepare_detailed_scan(&llm, &context(), &selection(vec![small.clone()]))
            .unwrap()
            .bytes()
            .unwrap()
            .len();
    let plan = prepare_detailed_scan(
        &llm,
        &context(),
        &selection(vec![small.clone(), huge.clone()]),
    )
    .unwrap();
    let mut forged = plan.clone();
    forged.source_map[&huge.source.source_id] = json!(huge.source);
    assert_eq!(
        forged.validate(&llm).unwrap_err().code,
        "MODEL_PLAN_IDENTITY_MISMATCH"
    );
    for id in [huge.source.source_id, format!("src_{}", "f".repeat(64))] {
        let mut claim = item(&small, "日期待定");
        claim["source_ids"] = json!([small.source.source_id, id]);
        let (result, call) = execute(&llm, &plan, json!({"schema_version":5,"items":[claim]}));
        assert_eq!(result.unwrap_err().code, "MODEL_RESPONSE_INVALID");
        assert_eq!(call["status"], "failed");
    }
    let (result, _) = execute(&llm, &plan, json!({"schema_version":5,"items":[]}));
    assert!(result.unwrap().items.is_empty());
}

#[test]
fn only_detailed_plans_reject_titles_longer_than_160_unicode_characters() {
    let llm = llm();
    let full = selection(vec![notes("调整金额仍待审批。")]);
    let plan = prepare_detailed_scan(&llm, &context(), &full).unwrap();
    let short = "🦀".repeat(160);
    let long = format!("{short}元");
    let response =
        |title: &str| json!({"schema_version":5,"items":[item(&full.materials[0], title)]});
    let allowed = response(&short);
    let oversized = response(&long);
    let output = execute(&llm, &plan, allowed).0.unwrap();
    assert_eq!(output.items[0].title, short);
    let (rejected, call) = execute(&llm, &plan, oversized.clone());
    assert_eq!(rejected.unwrap_err().code, "MODEL_RESPONSE_INVALID");
    assert_eq!(call["status"], "failed");
    let legacy = serde_json::from_str(include_str!("fixtures/retired/plan-v6-title.json")).unwrap();
    assert_eq!(
        execute(&llm, &legacy, oversized).0.unwrap().items[0].title,
        long
    );
}

#[test]
fn matching_json_numbers_still_require_the_same_frozen_sign_bit() {
    let mut config = llm();
    let full = selection(vec![notes("记录温度参数")]);
    for original in [0.0, -0.0] {
        config.temperature = original;
        let plan = prepare_detailed_scan(&config, &context(), &full).unwrap();
        plan.validate_identity(&config).unwrap();
        let mut changed = plan.clone();
        changed.request["temperature"] = json!(-original);
        assert_eq!(changed.request, plan.request);
        assert_ne!(changed.bytes().unwrap(), plan.bytes().unwrap());
        assert_eq!(
            changed.validate_identity(&config).unwrap_err().code,
            "MODEL_PLAN_IDENTITY_MISMATCH"
        );
        changed.request["temperature"] = json!(original);
        changed.request["messages"][1]["content"] = json!("改写后的请求");
        assert_eq!(
            changed.validate_identity(&config).unwrap_err().code,
            "MODEL_PLAN_IDENTITY_MISMATCH"
        );
    }
}

#[test]
fn request_capacity_uses_the_exact_frozen_bytes_only_for_new_sends() {
    let ctx = context();
    let full = selection(vec![notes("采购「A」\n报价为 ¥120，待审批。")]);
    let mut config = llm();
    let plan = prepare_detailed_scan(&config, &ctx, &full).unwrap();
    let reply = Reply {
        request: plan.bytes().unwrap(),
        response: json!({"schema_version":5,"items":[item(&full.materials[0], "采购待审批")]}),
        sent: AtomicUsize::new(0),
    };
    let dir = tempfile::tempdir().unwrap();
    let (store, snapshots) = prepared_stores(&dir, &ctx, &plan);
    let execute = |llm: &Llm| {
        let started = Instant::now();
        ModelRunner {
            store: &store,
            snapshots: &snapshots,
            transport: &reply,
            llm,
            allow_new_calls: true,
            run_id: &ctx.run_id,
            started_at: ctx.started_at,
            started,
            deadline: started + Duration::from_secs(60),
        }
        .execute(&plan)
    };
    config.max_request_utf8_bytes = reply.request.len() - 1;
    assert_eq!(
        plan.validate(&config).unwrap_err().code,
        "MODEL_REQUEST_TOO_LARGE"
    );
    assert_eq!(
        execute(&config).unwrap_err().code,
        "MODEL_REQUEST_TOO_LARGE"
    );
    assert!(store.calls(&ctx.run_id).unwrap().is_empty());
    assert_eq!(reply.sent.load(Ordering::Relaxed), 0);
    config.max_request_utf8_bytes += 1;
    plan.validate(&config).unwrap();
    let sent = execute(&config).unwrap();
    assert!(!sent.reused);
    config.max_request_utf8_bytes -= 1;
    let replay = execute(&config).unwrap();
    assert!(replay.reused);
    assert_eq!(sent.call_id, replay.call_id);
    assert_eq!(reply.sent.load(Ordering::Relaxed), 1);
    let calls = store.calls(&ctx.run_id).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["request_sha256"], digest(&reply.request));
}

#[test]
fn lower_output_limit_replays_frozen_v6_and_v7_calls_and_bounds_new_sends() {
    let ctx = context();
    let full = selection(vec![notes("预算仍待审批。")]);
    let response = json!({"schema_version":5,"items":[item(&full.materials[0], "预算待审批")]});
    for detailed in [false, true] {
        let mut original = llm();
        let token_field = if detailed {
            original.provider = "openai".into();
            original.reasoning_effort = Some("medium".into());
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        let prepare = |config: &Llm| {
            if detailed {
                prepare_detailed_scan(config, &ctx, &full).unwrap()
            } else {
                serde_json::from_str(if config.verified_max_output_tokens == Some(2048) {
                    include_str!("fixtures/retired/plan-v6-tokens2048.json")
                } else {
                    include_str!("fixtures/retired/plan-v6-tokens4096.json")
                })
                .unwrap()
            }
        };
        let plan = prepare(&original);
        assert_eq!(plan.request[token_field], 4096);
        let mut lower = original.clone();
        lower.verified_max_output_tokens = Some(2048);
        let dir = tempfile::tempdir().unwrap();
        let (store, snapshots) = prepared_stores(&dir, &ctx, &plan);
        let reply = Reply {
            request: plan.bytes().unwrap(),
            response: response.clone(),
            sent: AtomicUsize::new(0),
        };
        let started = Instant::now();
        let runner = ModelRunner {
            store: &store,
            snapshots: &snapshots,
            transport: &reply,
            llm: &original,
            allow_new_calls: true,
            run_id: &ctx.run_id,
            started_at: ctx.started_at,
            started,
            deadline: started + Duration::from_secs(60),
        };
        let mut recovery = ModelRunner {
            llm: &lower,
            allow_new_calls: false,
            ..runner
        };

        // A pending frozen request cannot silently change bytes or its authorization.
        assert_eq!(
            recovery.execute(&plan).unwrap_err().code,
            "RECOVERY_CONFIG_CHANGED"
        );
        recovery.allow_new_calls = true;
        assert_eq!(
            recovery.execute(&plan).unwrap_err().code,
            "MODEL_OUTPUT_LIMIT_INVALID"
        );
        assert!(store.calls(&ctx.run_id).unwrap().is_empty());
        assert_eq!(reply.sent.load(Ordering::Relaxed), 0);

        let first = runner.execute(&plan).unwrap();
        let calls = store.calls(&ctx.run_id).unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["request_sha256"], digest(&reply.request));
        recovery.allow_new_calls = false;
        let restored = recovery.execute(&plan).unwrap();
        assert!(restored.reused);
        assert_eq!(restored.call_id, first.call_id);
        assert_eq!(restored.effective.bytes().unwrap(), reply.request);
        assert_eq!(json!(restored.output.items), response["items"]);

        let mut altered = plan.clone();
        altered.request[token_field] = json!(2048);
        assert_eq!(
            recovery.execute(&altered).unwrap_err().code,
            "MODEL_PLAN_IDENTITY_MISMATCH"
        );
        let mut other_model = lower.clone();
        other_model.model_id.push_str("-other");
        assert_eq!(
            ModelRunner {
                llm: &other_model,
                ..recovery
            }
            .execute(&plan)
            .unwrap_err()
            .code,
            "MODEL_PLAN_IDENTITY_MISMATCH"
        );
        assert_eq!(store.calls(&ctx.run_id).unwrap(), calls);
        assert_eq!(reply.sent.load(Ordering::Relaxed), 1);

        let new_plan = prepare(&lower);
        assert_eq!(new_plan.request[token_field], 2048);
        assert_eq!(new_plan.request["messages"], plan.request["messages"]);
        assert!(execute(&lower, &new_plan, response.clone()).0.is_ok());
    }
}

#[test]
fn file_turn_prefers_an_affordable_total_and_keeps_original_display_order() {
    let mut config = llm();
    let mut ordinary = row("a.xlsx", 1, "普通行");
    ordinary.priority = 2;
    let other_file = row("b.xlsx", 1, "另一份报表的行");
    let total = row("a.xlsx", 9, "合计 120 万元");
    let full = selection(vec![ordinary, other_file.clone(), total.clone()]);
    let expected = selection(vec![other_file, total]);
    config.max_request_utf8_bytes = prepare_detailed_scan(&config, &context(), &expected)
        .unwrap()
        .bytes()
        .unwrap()
        .len();
    let plan = prepare_detailed_scan(&config, &context(), &full).unwrap();
    let sent: Selection = serde_json::from_value(plan.target["selection"].clone()).unwrap();
    assert_eq!(json!(sent.materials), json!(expected.materials));
    assert_eq!(sent.summary.selected_files, 2);
    assert_eq!(sent.summary.omissions["budget"], 1);
    let wire: Value =
        serde_json::from_str(plan.request["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(
        wire["sources"][0]["source_id"],
        expected.materials[0].source.source_id
    );
    assert_eq!(
        wire["sources"][1]["source_id"],
        expected.materials[1].source.source_id
    );
}

#[test]
fn frozen_v6_request_bytes_and_response_rules_remain_authoritative() {
    let llm = llm();
    let full = selection(vec![notes("Budget 42")]);
    let frozen: PlannedStep =
        serde_json::from_str(include_str!("fixtures/retired/plan-v6-budget.json")).unwrap();
    frozen.validate(&llm).unwrap();
    assert_eq!(frozen.version, 6);
    assert_eq!(frozen.target["summary_prompt_version"], 6);
    // Historical v6 wire bytes for this date, source, model and temperature.
    assert_eq!(
        digest(&frozen.bytes().unwrap()),
        "ee3c8b66e53cdd91fa1e69688ef5d429842f0d34465c70d0717109fbff27de6f"
    );
    let claim = item(&full.materials[0], "Budget confirmed");
    assert_eq!(
        execute(&llm, &frozen, json!({"schema_version":5,"items":[claim]}))
            .0
            .unwrap()
            .items
            .len(),
        1
    );
    assert_eq!(
        execute(&llm, &frozen, json!({"schema_version":5,"items":[]}))
            .0
            .unwrap_err()
            .code,
        "MODEL_RESPONSE_INVALID"
    );
    let mut altered = frozen;
    altered.version = 7;
    assert!(altered.validate(&llm).is_err());
    let mut detailed = prepare_detailed_scan(&llm, &context(), &full).unwrap();
    detailed.target["summary_limits"] = json!({"max_chars":1500,"max_items":5});
    assert!(detailed.validate(&llm).is_err());
}

#[test]
fn historical_v6_prompt_tags_rebuild_their_frozen_requests() {
    let llm = llm();
    let base: PlannedStep =
        serde_json::from_str(include_str!("fixtures/retired/plan-v6-budget.json")).unwrap();
    let system = base.request["messages"][0]["content"].as_str().unwrap();
    let original_schema: Value = serde_json::from_str(system.rsplit_once('\n').unwrap().1).unwrap();
    let templates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
    // Compare to independent LF digests from 99114f89 before checking either line ending.
    for (tag, file, cap, compacting, expected_lf_hash) in [
        (
            None,
            "personal_daily_prompt_v5.md",
            600,
            false,
            "e336e7b504060a6d4da61f00691904401c26ebe3d34a5d629d18646eb7db0764",
        ),
        (
            Some(2),
            "personal_daily_prompt_v5_compact.md",
            600,
            false,
            "23e4199f41a5192fa1eb18bbd326d1dffe4326483e206f3257b1e1dc5fc5ba31",
        ),
        (
            Some(3),
            "personal_daily_scan_prompt_v5.md",
            600,
            false,
            "7f2b765f7d6ea0a38e25443afd0377f449ce533d10bf82ac043d061cef12a0b8",
        ),
        (
            Some(4),
            "personal_daily_scan_prompt_v6.md",
            600,
            false,
            "5823d261a7d2ee7765d5dc6107907431fe8319b8e9327ecc111bc0194bab9b90",
        ),
        (
            Some(5),
            "personal_daily_compact_prompt_v6.md",
            600,
            true,
            "dfde0238826af2e3214dfb1ea41f67dbb485aaaf1438eafca8cab9496c1e4da9",
        ),
        (
            Some(6),
            "personal_daily_scan_prompt_v7.md",
            1500,
            false,
            "433a91bd9baf820215f6987957f72d7b58753dd2e0356b455a44bf3ef953e3a2",
        ),
        (
            Some(7),
            "personal_daily_compact_prompt_v7.md",
            1500,
            true,
            "948010d9a716500c7642d3cd485e2dc44e1853cabfd42130387040ac5c0b47ba",
        ),
    ] {
        let mut plan = base.clone();
        plan.target
            .as_object_mut()
            .unwrap()
            .remove("summary_prompt_version");
        if let Some(tag) = tag {
            plan.target["summary_prompt_version"] = json!(tag);
        }
        plan.target["summary_limits"]["max_chars"] = json!(cap);
        let mut schema = original_schema.clone();
        if compacting {
            let mut claim = item(&notes("Budget 42"), "A");
            claim["text"] = json!("字".repeat(cap));
            plan.logical_step = "personal_summary.compact".into();
            plan.target["summary_draft"] = json!([claim]);
            claim["item_id"] = json!(1);
            schema["items"][0]["item_id"] = json!(1);
            let input = json!({"date":plan.target["date"], "draft_items":[claim],
                "draft_chars":cap + 1, "max_chars":cap, "target_chars":560});
            plan.request["messages"][1]["content"] = json!(input.to_string());
        }
        plan.schema_sha256 = digest(schema.to_string().as_bytes());
        let lf = fs::read_to_string(templates.join(file))
            .unwrap()
            .replace("\r\n", "\n");
        assert_eq!(digest(lf.as_bytes()), expected_lf_hash, "{file}");
        for prompt in [lf.clone(), lf.replace('\n', "\r\n")] {
            plan.prompt_sha256 = digest(prompt.as_bytes());
            plan.request["messages"][0]["content"] = json!(format!("{prompt}\n{schema}"));
            plan.validate_identity(&llm)
                .unwrap_or_else(|e| panic!("{file}: {e}"));
        }
    }
}

#[test]
fn explicit_invalid_legacy_prompt_tags_preserve_error_precedence() {
    let llm = llm();
    let mut plan: PlannedStep =
        serde_json::from_str(include_str!("fixtures/retired/plan-v6-budget.json")).unwrap();
    for tag in [
        Value::Null,
        json!("6"),
        json!(4.0),
        json!(-1),
        json!(1),
        json!(8),
    ] {
        plan.target["summary_prompt_version"] = tag;
        let error = plan.validate_identity(&llm).unwrap_err();
        assert_eq!(error.code, "MODEL_PLAN_INVALID");
        assert_eq!(error.message, "个人日报提示词版本无效");
    }
    plan.source_map = json!({});
    let error = plan.validate_identity(&llm).unwrap_err();
    assert_eq!(error.code, "MODEL_PLAN_IDENTITY_MISMATCH");
    assert_eq!(error.message, "个人日报来源与冻结材料不一致");
    plan.request["max_tokens"] = json!(0);
    let error = plan.validate_identity(&llm).unwrap_err();
    assert_eq!(error.code, "MODEL_PLAN_IDENTITY_MISMATCH");
    assert_eq!(error.message, "冻结模型请求缺少有效的输出上限");
}
