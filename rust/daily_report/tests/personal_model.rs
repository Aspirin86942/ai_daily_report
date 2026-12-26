use ai_daily_report::{
    snapshots::SnapshotRef,
    store::{CallCompletion, CallReservation, Store},
    types::{new_run_id, RunContext},
};
use chrono::Utc;
use serde_json::json;
use std::sync::{Arc, Barrier};

#[test]
fn personal_access_then_disk_peak_then_transport_preparation_on_frozen_retries() {
    use ai_daily_report::{
        config::AppConfig,
        model::transport::{HttpResponse, ModelTransport, TransportFailure},
        run::{run_daily, App},
        snapshots::canonical_json,
        types::{shanghai, Period, ReportMode, ReportRequest, ReportSource},
        ReportError,
    };
    use serde_json::Value;
    use std::{
        fs,
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };

    struct Unconfigured(Arc<AtomicUsize>);
    impl ModelTransport for Unconfigured {
        fn prepare(&self) -> Result<(), ReportError> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Err(ReportError::new("MODEL_CREDENTIAL_MISSING", "本地替身"))
        }
        fn send(&self, _: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
            panic!("preparation must stop this request")
        }
    }

    struct Revoke {
        settings: std::path::PathBuf,
        restricted: Value,
        hooks: Arc<AtomicUsize>,
        checks: Arc<AtomicUsize>,
    }
    impl ModelTransport for Revoke {
        fn check_access(&self) -> Result<(), ReportError> {
            self.checks.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        fn before_send(&self) -> Result<(), ReportError> {
            self.hooks.fetch_add(1, Ordering::Relaxed);
            fs::write(&self.settings, self.restricted.to_string())?;
            Ok(())
        }
        fn send(&self, _: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
            panic!("permission revoked before dispatch")
        }
    }

    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("config")).unwrap();
    fs::create_dir(root.path().join("work")).unwrap();
    let note = root.path().join("work/note.md");
    fs::write(&note, "核对当日资料").unwrap();
    let settings = root.path().join("config/settings.yaml");
    let original = json!({
        "paths":{"work_dir":"work"}, "archive":{"allow_work_dir_for_model":true},
        "llm":{"context_window_tokens":128000, "verified_max_output_tokens":4096}
    });
    fs::write(&settings, original.to_string()).unwrap();
    let config = AppConfig::load_with_env(root.path(), None, &Default::default()).unwrap();
    let now = chrono::DateTime::<Utc>::from(fs::metadata(note).unwrap().modified().unwrap());
    let day = now.with_timezone(&shanghai()).date_naive();
    let mut app = App::open(config, now).unwrap();
    let prepared = Arc::new(AtomicUsize::new(0));
    app.transport = Box::new(Unconfigured(Arc::clone(&prepared)));
    let request = || ReportRequest {
        context: RunContext::new(new_run_id(), now, day, String::new()).unwrap(),
        period: Period {
            mode: ReportMode::Daily,
            source: ReportSource::Scan,
            start: day,
            end: day,
            label: day.to_string(),
        },
        input: String::new(),
        save: true,
        dry_run: false,
        scheduled: false,
        regeneration_reason: None,
    };
    let initial = request();
    let id = initial.context.run_id.clone();
    assert_eq!(
        run_daily(initial, &app).unwrap_err().code,
        "MODEL_CREDENTIAL_MISSING"
    );
    let saved = app.store.get(&id).unwrap();
    let session = app.processing.as_ref().unwrap();
    let path = session.snapshots_dir().join(saved.snapshot_path.unwrap());
    let frozen = fs::read(&path).unwrap();
    let input: Value = serde_json::from_slice(&frozen).unwrap();
    assert_eq!(input["plan"]["version"], 8);
    let peak = 2 * 1024 * 1024
        + canonical_json(&input["plan"]["request"]).unwrap().len() as u64
        + canonical_json(&input["plan"]).unwrap().len() as u64;
    let quota = &session.quota;
    let _held = quota
        .reserve(quota.available_bytes().unwrap() - peak)
        .unwrap();
    let one = quota.reserve(1).unwrap();
    let mut restricted = original.clone();
    restricted["scanner"]["ignored_patterns"] = json!(["note.md"]);
    fs::write(&settings, restricted.to_string()).unwrap();
    assert_eq!(
        run_daily(request(), &app).unwrap_err().code,
        "ARCHIVE_MODEL_PERMISSION_DENIED"
    );
    fs::write(&settings, original.to_string()).unwrap();
    assert_eq!(
        run_daily(request(), &app).unwrap_err().code,
        "PROCESSING_CACHE_FULL"
    );
    assert_eq!(prepared.load(Ordering::Relaxed), 1);
    drop(one);
    assert_eq!(
        run_daily(request(), &app).unwrap_err().code,
        "MODEL_CREDENTIAL_MISSING"
    );
    assert_eq!(prepared.load(Ordering::Relaxed), 2);
    assert_eq!(quota.available_bytes().unwrap(), peak);
    assert!(app.store.calls(&id).unwrap().is_empty());

    let hooks = Arc::new(AtomicUsize::new(0));
    let checks = Arc::new(AtomicUsize::new(0));
    app.transport = Box::new(Revoke {
        settings,
        restricted,
        hooks: Arc::clone(&hooks),
        checks: Arc::clone(&checks),
    });
    assert_eq!(
        run_daily(request(), &app).unwrap_err().code,
        "ARCHIVE_MODEL_PERMISSION_DENIED"
    );
    assert_eq!(hooks.load(Ordering::Relaxed), 1);
    assert_eq!(checks.load(Ordering::Relaxed), 2);
    let calls = app.store.calls(&id).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["status"], "failed");
    assert_eq!(calls[0]["error_code"], "ARCHIVE_MODEL_PERMISSION_DENIED");
    assert!(calls[0]["response_path"].is_null());
    assert_eq!(fs::read(path).unwrap(), frozen);
    assert!(app.store.current(&day.to_string()).unwrap().is_none());
}

#[test]
fn deferred_commit_failure_cannot_publish_a_call_id_or_spend_an_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
    let id = new_run_id();
    let context = RunContext::new(id.clone(), now, now.date_naive(), "b".repeat(64)).unwrap();
    let request = SnapshotRef {
        path: "input.json".into(),
        sha256: "a".repeat(64),
    };
    store
        .create_personal(&context, "report", &id, None, now)
        .unwrap();
    store
        .prepare(&id, &request, &request.sha256, &[], now)
        .unwrap();
    let before = store.get(&id).unwrap();
    // 最后一条 UPDATE 和触发器均能执行成功，直到 COMMIT 才发现外键缺失。
    let conn = store.connection().unwrap();
    conn.execute_batch(
        "CREATE TABLE commit_parent(id INTEGER PRIMARY KEY);
         CREATE TABLE commit_guard(id INTEGER REFERENCES commit_parent(id) DEFERRABLE INITIALLY DEFERRED);
         CREATE TRIGGER check_reservation AFTER UPDATE OF phase ON report_runs
         WHEN NEW.phase='generating' BEGIN INSERT INTO commit_guard VALUES(1); END;",
    ).unwrap();
    let reserve = || {
        store.reserve_call(CallReservation {
            run_id: &id,
            fingerprint: &request.sha256,
            logical_step: "personal_summary",
            request: &request,
            job_id: None,
            audit: &json!({}),
            max_attempts: 1,
            now,
        })
    };
    let count = || {
        store
            .personal_calls(&context.scope_id, &context.target_date.to_string())
            .unwrap()
    };
    assert_eq!(reserve().unwrap_err().code, "REPORT_DATABASE_FAILED");
    assert_eq!(store.get(&id).unwrap(), before);
    assert_eq!(count(), 0);
    assert!(store.calls(&id).unwrap().is_empty());

    conn.execute("INSERT INTO commit_parent VALUES(1)", [])
        .unwrap();
    let call_id = reserve().unwrap();
    let calls = store.calls(&id).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["call_id"], call_id);
    assert_eq!(calls[0]["attempt"], 1);
    assert_eq!(count(), 1);
}

#[test]
fn concurrent_calls_and_unknown_results_remain_counted_without_blocking_after_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let now = Utc::now();
    let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
    let reference = SnapshotRef {
        path: "input.json".into(),
        sha256: "a".repeat(64),
    };
    let mut ids = Vec::new();
    for _ in 0..8 {
        let id = new_run_id();
        let context = RunContext::new(id.clone(), now, now.date_naive(), "b".repeat(64)).unwrap();
        store.create(&context, "preview", &id, None, now).unwrap();
        store.register_personal_run(&id).unwrap();
        store
            .prepare(&id, &reference, &reference.sha256, &[], now)
            .unwrap();
        ids.push(id);
    }
    let barrier = Arc::new(Barrier::new(ids.len()));
    let results = std::thread::scope(|scope| {
        let handles: Vec<_> = ids
            .iter()
            .map(|id| {
                let barrier = Arc::clone(&barrier);
                let store = &store;
                let reference = &reference;
                scope.spawn(move || {
                    barrier.wait();
                    store.reserve_call(CallReservation {
                        run_id: id,
                        fingerprint: &reference.sha256,
                        logical_step: "personal_summary",
                        request: reference,
                        job_id: None,
                        audit: &json!({"fixture":"personal"}),
                        max_attempts: 3,
                        now,
                    })
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert!(results.iter().all(Result::is_ok));
    let calls: Vec<_> = results.into_iter().filter_map(Result::ok).collect();
    for (call, status) in calls
        .iter()
        .zip(["failed", "unknown", "succeeded"].into_iter().cycle())
    {
        if status == "unknown" {
            continue;
        } // Simulate process exit after durable reservation.
        store
            .finish_call(CallCompletion {
                call_id: *call,
                status,
                response: Some(&reference),
                usage: json!({}),
                error_code: if status == "failed" {
                    Some("MODEL_TIMEOUT")
                } else {
                    None
                },
                duration_ms: 1,
                now,
            })
            .unwrap();
    }
    {
        use ai_daily_report::infra::locking::ReportLock;
        let lock =
            ReportLock::acquire(&store.path, "personal_work", std::time::Duration::ZERO).unwrap();
        store.recover_interrupted(now, &lock).unwrap();
        assert_eq!(
            store
                .connection()
                .unwrap()
                .query_row(
                    "SELECT count(*) FROM report_model_calls WHERE status='unknown'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            3
        );
    }
    for id in &ids {
        store
            .fail(
                id,
                "RUN_INTERRUPTED",
                false,
                now + chrono::Duration::seconds(2),
            )
            .unwrap();
    }
    store
        .compact_personal(now + chrono::Duration::days(31), dir.path())
        .unwrap();
    drop(store);
    let store = Store::open(&dir.path().join("reports.sqlite3"), now).unwrap();
    let summary: String = store
        .connection()
        .unwrap()
        .query_row(
            "SELECT value FROM report_metadata WHERE key=?",
            [format!(
                "personal_summary:personal_work:{}",
                now.date_naive()
            )],
            |r| r.get(0),
        )
        .unwrap();
    let summary: serde_json::Value = serde_json::from_str(&summary).unwrap();
    assert_eq!(summary["runs"], 8);
    assert_eq!(summary["failures"], 8);
    assert_eq!(summary["calls"], 8);
    assert_eq!(summary["elapsed_ms_total"], 16_000);
    assert_eq!(summary["last_run"]["elapsed_ms"], 2_000);
    assert_eq!(
        store
            .personal_calls("personal_work", &now.date_naive().to_string())
            .unwrap(),
        8
    );
    assert_eq!(
        store
            .connection()
            .unwrap()
            .query_row("SELECT count(*) FROM report_model_calls", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    let id = new_run_id();
    let context = RunContext::new(id.clone(), now, now.date_naive(), "b".repeat(64)).unwrap();
    store.create(&context, "preview", &id, None, now).unwrap();
    store.register_personal_run(&id).unwrap();
    store
        .prepare(&id, &reference, &reference.sha256, &[], now)
        .unwrap();
    let reserve = || {
        store.reserve_call(CallReservation {
            run_id: &id,
            fingerprint: &reference.sha256,
            logical_step: "personal_summary",
            request: &reference,
            job_id: None,
            audit: &json!({"fixture":"personal"}),
            max_attempts: 3,
            now,
        })
    };
    reserve().unwrap();
    assert_eq!(
        store
            .personal_calls("personal_work", &now.date_naive().to_string())
            .unwrap(),
        9
    );
    assert_eq!(store.calls(&id).unwrap().len(), 1);
}
