#[path = "support/worker_path.rs"]
mod worker_path;
use ai_daily_report::{
    config::AppConfig,
    health,
    model::{
        plan::PlannedStep,
        transport::{HttpResponse, ModelTransport, TransportFailure},
    },
    operations,
    reports::personal::{
        PersonalReport, Selection, MAX_FILE_CHARS, MAX_REPORT_BYTES, SCAN_TEMPLATE_V7,
    },
    run::{run_daily, App},
    snapshots::{SnapshotRef, SnapshotStore},
    types::{new_run_id, utc_window, Period, ReportMode, ReportRequest, ReportSource, RunContext},
};
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, File, FileTimes},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, UNIX_EPOCH},
};

struct Model(Arc<Mutex<Vec<Value>>>);

fn model_response(items: Vec<Value>) -> HttpResponse {
    let response = json!({"schema_version":5,"items":items});
    HttpResponse {
        status: 200,
        body: serde_json::to_vec(&json!({
            "choices":[{"finish_reason":"stop","message":{"content":response.to_string()}}],
            "usage":{"prompt_tokens":100,"completion_tokens":100}
        }))
        .unwrap(),
    }
}

impl ModelTransport for Model {
    fn send(&self, bytes: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
        let request: Value = serde_json::from_slice(bytes).unwrap();
        assert!(request["messages"][0]["content"]
            .as_str()
            .unwrap()
            .starts_with(ai_daily_report::model::personal::SCAN_PROMPT_V9));
        let input: Value =
            serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(input["max_chars"], 20_000);
        let sources = input["sources"].as_array().unwrap();
        let source = sources
            .iter()
            .find(|source| source["text"].as_str().unwrap().contains("120"))
            .unwrap();
        let id = source["source_id"].clone();
        self.0.lock().unwrap().push(input);
        Ok(model_response(vec![json!({
            "title":"方案仍待审批", "text":"金额 120 元，满足条件后生效；责任人与截止日期待确认。",
            "kind":"attention", "statement_kind":"observed", "source_ids":[id]
        })]))
    }
}

fn install_pdf_worker(program_dir: &Path) {
    let worker = worker_path::pdf_worker();
    fs::copy(&worker, program_dir.join(worker.file_name().unwrap())).unwrap();
    fs::copy(
        worker.with_file_name("pdfium.dll"),
        program_dir.join("pdfium.dll"),
    )
    .unwrap();
}

fn large_corpus(fixture: &Fixture) {
    let start = utc_window(fixture.day).unwrap().0;
    for index in 0..40 {
        fixture.file(
            &format!("{index}.md"),
            &"金额待核对，未经审批不得生效。\n".repeat(350),
            start,
        );
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    app: App,
    day: NaiveDate,
    sent: Arc<Mutex<Vec<Value>>>,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("config")).unwrap();
        fs::create_dir(dir.path().join("work")).unwrap();
        fs::write(dir.path().join("config/settings.yaml"),json!({
            "paths":{"work_dir":"work"}, "report":{"profile":"personal"},
            "archive":{"allow_work_dir_for_model":true},
            "llm":{"max_request_utf8_bytes":256000,"context_window_tokens":256000,"verified_max_output_tokens":8192,"max_tokens":4096},
            "recovery":{"enforce_model_budgets":false}
        }).to_string()).unwrap();
        let mut config = AppConfig::load_with_env(dir.path(), None, &BTreeMap::new()).unwrap();
        config.pdf_worker_path = worker_path::pdf_worker();
        assert_eq!(
            config.scanner.max_workers,
            Some(std::thread::available_parallelism().map_or(1, |n| n.get().min(4)) as u64)
        );
        assert_eq!(config.scanner.total_max_chars, Some(MAX_FILE_CHARS as u64));
        assert_eq!(config.scanner.total_deadline_ms, Some(120_000));
        let mut app = App::open(config, Utc::now()).unwrap();
        let sent = Arc::new(Mutex::new(vec![]));
        app.transport = Box::new(Model(sent.clone()));
        let day = Utc::now()
            .with_timezone(&ai_daily_report::types::shanghai())
            .date_naive()
            .pred_opt()
            .unwrap();
        Self {
            _dir: dir,
            app,
            day,
            sent,
        }
    }
    fn file(&self, name: &str, text: &str, at: DateTime<Utc>) {
        self.file_bytes(name, text.as_bytes(), at);
    }
    fn file_bytes(&self, name: &str, bytes: &[u8], at: DateTime<Utc>) {
        let path = self.app.config.paths.work_dir.join(name);
        fs::write(&path, bytes).unwrap();
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(
                FileTimes::new()
                    .set_modified(UNIX_EPOCH + Duration::from_secs(at.timestamp() as u64)),
            )
            .unwrap();
    }
    fn request(&self) -> ReportRequest {
        ReportRequest {
            context: RunContext::new(new_run_id(), Utc::now(), self.day, String::new()).unwrap(),
            period: Period {
                mode: ReportMode::Daily,
                source: ReportSource::Scan,
                start: self.day,
                end: self.day,
                label: self.day.to_string(),
            },
            input: String::new(),
            save: true,
            dry_run: false,
            scheduled: true,
            regeneration_reason: None,
        }
    }
    fn cached_observations(&self) -> i64 {
        rusqlite::Connection::open(&self.app.config.index_db_path)
            .unwrap()
            .query_row("SELECT count(*) FROM scan_snapshots", [], |r| r.get(0))
            .unwrap()
    }

    fn freeze_detailed(&self, context: RunContext) -> (SnapshotStore, SnapshotRef, PlannedStep) {
        self.freeze_detailed_with(context, |_| {})
    }

    fn freeze_detailed_with(
        &self,
        mut context: RunContext,
        change_outer: impl FnOnce(&mut Selection),
    ) -> (SnapshotStore, SnapshotRef, PlannedStep) {
        use ai_daily_report::{
            infra::json::fingerprint, model::personal::prepare_detailed_scan,
            reports::personal::DETAILED_SCAN_TEMPLATE,
        };
        let mut preview = self.request();
        preview.scheduled = false;
        preview.dry_run = true;
        let mut selection: Selection =
            serde_json::from_str(&run_daily(preview, &self.app).unwrap().markdown).unwrap();
        context.config_fingerprint = self.app.fingerprint(false).unwrap();
        let plan = prepare_detailed_scan(&self.app.config.llm, &context, &selection).unwrap();
        assert_eq!(plan.version, 7);
        plan.validate(&self.app.config.llm).unwrap();
        change_outer(&mut selection);
        selection.validate().unwrap();
        let mut frozen = json!({
            "version":6, "context":context, "selection":selection,
            "plan":plan, "template":DETAILED_SCAN_TEMPLATE
        });
        let input_fingerprint = fingerprint(&frozen).unwrap();
        frozen["input_fingerprint"] = json!(input_fingerprint);
        frozen["recovery_fingerprint"] = json!(self.app.fingerprint(true).unwrap());
        let id = &context.run_id;
        let now = context.started_at;
        self.app
            .store
            .create_personal(&context, "report", id, None, now)
            .unwrap();
        self.app.store.set_scanning(id, now).unwrap();
        let session = self.app.processing.as_ref().unwrap();
        let snapshots = SnapshotStore::with_quota(
            session.snapshots_dir(),
            ai_daily_report::processing_cache::MAX_BYTES,
            Arc::clone(&session.quota),
        )
        .unwrap();
        let input_ref = snapshots.put(id, "personal-input", &frozen).unwrap();
        let sources = selection
            .materials
            .iter()
            .map(|material| json!(material.source))
            .collect::<Vec<_>>();
        self.app
            .store
            .prepare(id, &input_ref, &input_fingerprint, &sources, now)
            .unwrap();
        (snapshots, input_ref, plan)
    }
}

#[test]
fn daily_scan_covers_calendar_boundaries_publishes_and_reuses_without_collection() {
    let f = Fixture::new();
    let (start, end) = utc_window(f.day).unwrap();
    let text = "金额 120 元。满足条件后生效；例外情况仍需审批，责任人与截止日期待确认。";
    f.file("start.md", text, start);
    f.file("end.md", text, end - chrono::Duration::seconds(1));
    f.file(
        "older.md",
        "previous day",
        start - chrono::Duration::seconds(1),
    );
    f.file("today.md", "next day", end);
    let request = f.request();
    assert_eq!(request.context.target_date, f.day);
    let result = run_daily(request, &f.app).unwrap();
    assert_eq!(result.action, "published");
    let sent = f.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    let sources = sent[0]["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 2);
    for source in sources {
        assert!(matches!(
            source["path"].as_str(),
            Some("start.md" | "end.md")
        ));
        assert!(source["text"]
            .as_str()
            .unwrap()
            .replace('\n', "")
            .ends_with(text));
        assert_eq!(source["parts"][0]["side"], "current");
    }
    drop(sent);
    let stored = f.app.store.get(&result.run_id).unwrap();
    let report: PersonalReport =
        serde_json::from_str(stored.report_json.as_deref().unwrap()).unwrap();
    report.validate().unwrap();
    for refs in report.evidence.values() {
        assert!(refs[0].version_id.starts_with("scan-content:"));
        assert!(!refs[0].ranges.is_empty());
    }
    let attachment = report.evidence_attachment.unwrap();
    assert!(attachment.markdown.contains("原文来自扫描时的观察"));
    assert!(attachment.markdown.contains("当天中间版本、已删除文件"));
    assert!(!f
        .app
        .config
        .paths
        .data_dir
        .join("daily_cache/archive")
        .exists());
    let check = health::check(&f.app.config, f.day, Utc::now()).unwrap();
    assert!(!check
        .checks
        .iter()
        .any(|c| matches!(c.code, "COLLECTION_GAP" | "PARSE_QUEUE")));
    let scans = f.cached_observations();
    fs::rename(
        &f.app.config.paths.work_dir,
        f.app.config.paths.work_dir.with_file_name("offline-work"),
    )
    .unwrap();
    let again = run_daily(f.request(), &f.app).unwrap();
    assert_eq!(again.action, "existing");
    assert_eq!(again.markdown, result.markdown);
    assert_eq!(f.cached_observations(), scans);
    assert_eq!(f.sent.lock().unwrap().len(), 1);
    let path = Path::new(result.output_path.as_ref().unwrap())
        .parent()
        .unwrap()
        .join(attachment.link(&f.day.to_string()));
    fs::remove_file(&path).unwrap();
    run_daily(f.request(), &f.app).unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), attachment.markdown);
}

#[test]
fn expanded_scan_material_reaches_model_and_large_attachment_is_restored_without_loss() {
    let mut f = Fixture::new();
    f.app.config.llm.max_request_utf8_bytes = 1_000_000;
    f.app.config.llm.context_window_tokens = Some(1_000_000);
    let start = utc_window(f.day).unwrap().0;
    let files: BTreeMap<_, _> = (0..30)
        .map(|index| {
            let name = format!("material-{index:02}.md");
            let text: String = (0..100)
                .map(|line| {
                    format!(
                        "材料 {index:02} 第 {line:03} 项：金额 120 元，审批条件和负责人待确认。\n"
                    )
                })
                .collect();
            f.file(&name, &text, start);
            (name, text)
        })
        .collect();
    let material_chars: usize = files.values().map(|text| text.chars().count()).sum();
    assert!(material_chars > 100_000);
    assert!(material_chars < MAX_FILE_CHARS);

    let result = run_daily(f.request(), &f.app).unwrap();
    assert_eq!(result.action, "published");
    let sent = f.sent.lock().unwrap();
    assert_eq!(
        sent.len(),
        1,
        "{}",
        f.app
            .store
            .get(&result.run_id)
            .unwrap()
            .report_json
            .unwrap()
    );
    let sources = sent[0]["sources"].as_array().unwrap();
    let mut received = BTreeMap::<&str, String>::new();
    for source in sources {
        let path = source["path"].as_str().unwrap();
        received
            .entry(path)
            .or_default()
            .push_str(source["text"].as_str().unwrap());
    }
    assert_eq!(received.len(), files.len());
    for (path, expected) in &files {
        let text = &received[path.as_str()];
        for line in expected.lines() {
            assert!(text.contains(line), "{path}: {line}");
        }
    }
    drop(sent);

    let stored = f.app.store.get(&result.run_id).unwrap();
    let report: PersonalReport =
        serde_json::from_str(stored.report_json.as_deref().unwrap()).unwrap();
    report.validate().unwrap();
    let envelope = json!({
        "input": stored.input_fingerprint,
        "report": report,
        "template": SCAN_TEMPLATE_V7,
    });
    let expected = ai_daily_report::snapshots::digest(
        &ai_daily_report::snapshots::canonical_json(&envelope).unwrap(),
    );
    assert_eq!(
        stored.publication_fingerprint.as_deref(),
        Some(expected.as_str())
    );
    assert_eq!(report.selection.selected_files, files.len() as u64);
    // 一份文件一个完整的扫描配置，材料块仍能单独定位和检查权限。
    let profiles: BTreeMap<_, _> = report
        .sources
        .iter()
        .filter(|s| s.coverage_limits.get("scan_admission").is_some())
        .map(|s| (s.source_id.as_str(), s))
        .collect();
    assert!(report.sources.len() > files.len());
    assert_eq!(profiles.len(), files.len());
    for source in &report.sources {
        let limits = &source.coverage_limits;
        let owner = profiles[limits["personal"]["file_source_id"].as_str().unwrap()];
        assert_eq!(owner.relative_path, source.relative_path);
        assert_eq!(owner.content_sha256, source.content_sha256);
        assert_eq!(
            limits["personal"]["absolute_path"],
            owner.coverage_limits["personal"]["absolute_path"]
        );
        assert!(limits["evidence_audit"]["excerpt_ranges"].is_array());
        for field in [
            "detected_format",
            "parser_version",
            "primary_status",
            "secondary_tags",
            "text_unverified",
        ] {
            assert_eq!(
                limits["evidence_audit"].get(field),
                owner.coverage_limits["evidence_audit"].get(field)
            );
        }
        if source.source_id != owner.source_id {
            assert!(limits.get("office").is_none());
            assert!(limits["evidence_audit"].get("algorithm_versions").is_none());
        }
    }
    let child = report
        .sources
        .iter()
        .position(|s| !profiles.contains_key(s.source_id.as_str()))
        .unwrap();
    let owner = report
        .sources
        .iter()
        .position(|s| {
            s.source_id == report.sources[child].coverage_limits["personal"]["file_source_id"]
        })
        .unwrap();
    for (index, pointer, value) in [
        (
            child,
            "/personal/file_source_id",
            json!(report.sources[child].source_id),
        ),
        (
            owner,
            "/personal/file_source_id",
            json!(report.sources[child].source_id),
        ),
        (child, "/personal/absolute_path", json!("another.md")),
        (child, "/evidence_audit/primary_status", json!("not_parsed")),
        (child, "/shared_file_metadata", json!(false)),
    ] {
        let mut bad = report.clone();
        *bad.sources[index]
            .coverage_limits
            .pointer_mut(pointer)
            .unwrap() = value;
        assert!(bad.validate().is_err(), "{pointer}");
    }
    let mut bad = report.clone();
    bad.sources[child].coverage_limits["evidence_audit"]["text_unverified"] = json!(true);
    assert!(bad.validate().is_err());
    assert!(report.selection.selected_chars >= material_chars);
    assert_eq!(report.selection.omissions.get("budget"), None);
    let attachment = report.evidence_attachment.as_ref().unwrap();
    assert!(attachment.markdown.len() > 100_000);
    assert!(report.output_bytes(&result.markdown) <= MAX_REPORT_BYTES);
    for text in files.values() {
        for line in text.lines() {
            assert!(attachment.markdown.contains(line));
        }
    }
    let mut frozen = BTreeMap::<&str, String>::new();
    for source in &report.sources {
        let path = source.relative_path.as_deref().unwrap();
        for evidence in &report.evidence[&source.source_id] {
            frozen.entry(path).or_default().push_str(&evidence.quote);
        }
    }
    for (path, expected) in &files {
        for line in expected.lines() {
            assert!(frozen[path.as_str()].contains(line), "{path}: {line}");
        }
    }
    let path = result.output_path.as_ref().unwrap();
    let evidence_path = path
        .parent()
        .unwrap()
        .join(attachment.link(&f.day.to_string()));
    let original = fs::read(path).unwrap();
    let original_evidence = attachment.markdown.as_bytes();
    assert_eq!(fs::read(&evidence_path).unwrap(), original_evidence);
    assert!(result
        .markdown
        .contains(&attachment.link(&f.day.to_string())));

    let scans = f.cached_observations();
    fs::rename(
        &f.app.config.paths.work_dir,
        f.app.config.paths.work_dir.with_file_name("offline-work"),
    )
    .unwrap();
    fs::remove_file(&evidence_path).unwrap();
    ai_daily_report::run::repair_output(&f.app, &f.day.to_string(), Utc::now()).unwrap();
    assert_eq!(fs::read(path).unwrap(), original);
    assert_eq!(fs::read(&evidence_path).unwrap(), original_evidence);
    let again = run_daily(f.request(), &f.app).unwrap();
    assert_eq!(again.action, "existing");
    assert_eq!(again.markdown, result.markdown);
    assert_eq!(f.cached_observations(), scans);
    assert_eq!(f.sent.lock().unwrap().len(), 1);
}

#[test]
fn magpie_scheduled_check_fails_before_scanning_but_dry_run_stays_offline() {
    struct Offline;
    impl ModelTransport for Offline {
        fn prepare(&self) -> Result<(), ai_daily_report::ReportError> {
            Err(ai_daily_report::ReportError::new(
                "MAGPIE_UNAVAILABLE",
                "offline",
            ))
        }
        fn send(&self, _: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
            panic!("an offline proxy must receive no materials")
        }
    }
    let mut f = Fixture::new();
    let vars = BTreeMap::from([
        ("DAILY_REPORT_LLM__LOCAL_MAGPIE".into(), "true".into()),
        ("DAILY_REPORT_LLM__PROVIDER".into(), "deepseek".into()),
        (
            "DAILY_REPORT_LLM__MODEL_ID".into(),
            "bochu/deepseek-flash".into(),
        ),
        (
            "DAILY_REPORT_LLM__BASE_URL".into(),
            "http://127.0.0.1:3425/v1".into(),
        ),
    ]);
    let mut config = AppConfig::load_with_env(f._dir.path(), None, &vars).unwrap();
    config.pdf_worker_path = worker_path::pdf_worker();
    f.app.config = config;
    f.app.transport = Box::new(Offline);
    f.file("one.md", "审批草稿待确认", utc_window(f.day).unwrap().0);
    let req = f.request();
    let id = req.context.run_id.clone();
    assert_eq!(
        run_daily(req, &f.app).unwrap_err().code,
        "MAGPIE_UNAVAILABLE"
    );
    assert!(f.app.store.calls(&id).unwrap().is_empty());
    assert!(!f.app.config.index_db_path.exists() || f.cached_observations() == 0);
    assert!(f.app.store.current(&f.day.to_string()).unwrap().is_none());
    let mut local = f.request();
    local.dry_run = true;
    let out = run_daily(local, &f.app).unwrap();
    assert_eq!(out.action, "dry_run");
    assert_eq!(out.model_calls, 0);
}

#[test]
fn expanded_context_admits_all_files_before_bounding_personal_material() {
    let mut f = Fixture::new();
    let settings_path = f.app.config.config_dir.join("settings.yaml");
    let mut settings: Value = serde_json::from_slice(&fs::read(&settings_path).unwrap()).unwrap();
    settings["scanner"]["context_max_chars"] = json!(5_000_000);
    settings["scanner"]["text_max_chars"] = json!(60_000);
    settings["scanner"]["text_excerpt_max_chars"] = json!(60_000);
    settings["llm"]["max_request_utf8_bytes"] = json!(1_600_000);
    settings["llm"]["context_window_tokens"] = json!(1_050_000);
    fs::write(&settings_path, settings.to_string()).unwrap();
    let mut config = AppConfig::load_with_env(f._dir.path(), None, &BTreeMap::new()).unwrap();
    config.pdf_worker_path = worker_path::pdf_worker();
    f.app.config = config;
    let start = utc_window(f.day).unwrap().0;
    let files: BTreeMap<_, _> = (0..12)
        .map(|index| {
            let path = format!("wide-context-{index:02}.md");
            let marker = format!("材料 {index:02}：");
            let line = format!(
                "{marker}{}。\n",
                "金额 120 元，审批条件和负责人待确认；".repeat(7)
            );
            f.file(&path, &line.repeat(300), start);
            (path, marker)
        })
        .collect();

    let result = run_daily(f.request(), &f.app).unwrap();
    assert_eq!(result.action, "published");
    let sent = f.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    let sources = sent[0]["sources"].as_array().unwrap();
    let mut seen_paths = std::collections::BTreeSet::new();
    for source in sources {
        let path = source["path"].as_str().unwrap();
        if source["text"]
            .as_str()
            .unwrap()
            .contains(files[path].as_str())
        {
            seen_paths.insert(path);
        }
    }
    assert_eq!(seen_paths.len(), files.len());
    let sent_chars: usize = sources
        .iter()
        .map(|source| source["text"].as_str().unwrap().chars().count())
        .sum();
    assert!(sent_chars > 100_000);
    assert!(sent_chars <= MAX_FILE_CHARS);
    drop(sent);

    let (parsed_files, parsed_chars): (i64, i64) =
        rusqlite::Connection::open(&f.app.config.index_db_path)
            .unwrap()
            .query_row(
                "SELECT count(*), coalesce(sum(length(content_text)), 0) FROM parse_cache",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
    assert_eq!(parsed_files, files.len() as i64);
    assert!(parsed_chars > 500_000);
    let stored = f.app.store.get(&result.run_id).unwrap();
    let report: PersonalReport =
        serde_json::from_str(stored.report_json.as_deref().unwrap()).unwrap();
    report.validate().unwrap();
    assert_eq!(report.selection.selected_files, files.len() as u64);
    // 本地留存的全部摘录与实际进入模型请求的材料分别计量。
    assert_eq!(report.selection.selected_chars, parsed_chars as usize);
    assert!(report.selection.selected_chars > sent_chars);
    assert_eq!(
        report
            .sources
            .iter()
            .map(|s| s.excerpt_chars)
            .sum::<usize>(),
        report.selection.selected_chars
    );
    assert_eq!(
        report.sources.iter().map(|s| s.model_chars).sum::<usize>(),
        sent_chars
    );
    assert_eq!(report.selection.omissions.get("read_failed"), None);
    assert!(!report
        .gaps
        .iter()
        .any(|gap| gap.code == "SOURCE_UNAVAILABLE"));
    assert!(report.sources.iter().all(|source| source.usable()));
}

#[test]
fn file_and_continuation_ids_use_unchanged_path_bytes_and_unicode_offsets() {
    use ai_daily_report::snapshots::digest;

    let f = Fixture::new();
    let path = "核对-A甲.md";
    let text = (1..=30)
        .map(|n| format!("## 小节 {n}\n第 {n} 项涉及金额 120 元，等待核对。🦀\n"))
        .collect::<String>();
    f.file(path, &text, utc_window(f.day).unwrap().0);
    let file_id = format!("src_{}", digest(path.as_bytes()));
    for _ in 0..2 {
        let mut request = f.request();
        request.dry_run = true;
        let outcome = run_daily(request, &f.app).unwrap();
        assert_eq!(outcome.model_calls, 0);
        let selection: Selection = serde_json::from_str(&outcome.markdown).unwrap();
        assert!(selection.materials.len() > 1);
        let mut start = 0;
        for material in selection.materials {
            let source = &material.source;
            let expected = if start == 0 {
                file_id.clone()
            } else {
                format!("src_{}", digest(format!("{file_id}/{start}").as_bytes()))
            };
            let personal = &source.coverage_limits["personal"];
            assert_eq!(personal["file_source_id"], file_id);
            assert_eq!(personal["excerpt_start"], start);
            assert_eq!(source.source_id, expected);
            assert_eq!(material.evidence[0].source_id, expected);
            source.validate().unwrap();
            start += material.text.chars().count();
        }
    }
    assert!(f.app.scan(&f.request()).unwrap().stats.snapshot_hit);
}

#[test]
fn scan_dry_run_keeps_budgets_and_reports_unread_ranges_without_model_calls() {
    let mut f = Fixture::new();
    // 显式限制材料总量，确保较低的用户设置仍触发可审计的截断。
    f.app.config.scanner.total_max_chars = Some(180_000);
    large_corpus(&f);
    let mut request = f.request();
    request.dry_run = true;
    let result = run_daily(request, &f.app).unwrap();
    assert_eq!(result.action, "dry_run");
    assert_eq!(result.model_calls, 0);
    let selection: Value = serde_json::from_str(&result.markdown).unwrap();
    let selected_chars = selection["summary"]["selected_chars"].as_u64().unwrap();
    assert!(selected_chars > 20_000);
    assert!(selected_chars <= 180_000);
    let gaps = selection["gaps"].as_array().unwrap();
    // 原来超过 1 MB 的正文和附件现在应当可以完整发布。
    assert!(!gaps
        .iter()
        .any(|gap| gap["code"] == "PERSONAL_REPORT_TOO_LARGE"));
    assert!(gaps.iter().any(|gap| gap["code"] == "PARSE_BOUNDED"
        || gap["code"] == "EXCERPT_BOUNDED"
        || gap["code"] == "SCAN_SOURCE_OMITTED"));
    assert!(f.sent.lock().unwrap().is_empty());
    assert!(f.app.store.current(&f.day.to_string()).unwrap().is_none());
    let observations = f.cached_observations();
    let mut request = f.request();
    request.dry_run = true;
    run_daily(request, &f.app).unwrap();
    assert_eq!(f.cached_observations(), observations);
    let execution = f.app.scan(&f.request()).unwrap().stats;
    assert_eq!(execution.parse_attempt_count, 0);
    assert!(execution.snapshot_hit);
    assert!(execution.parse_cache_lookup_count > 0);
    assert_eq!(execution.parse_cache_all_hit, Some(true));
}

#[test]
fn oversized_selected_material_keeps_the_previous_publication_and_frozen_input() {
    let f = Fixture::new();
    f.file(
        "prior.md",
        "金额 120 元，审批后生效。",
        utc_window(f.day).unwrap().0,
    );
    let original = run_daily(f.request(), &f.app).unwrap();
    let path = original.output_path.unwrap();
    let report: PersonalReport = serde_json::from_str(
        f.app
            .store
            .get(&original.run_id)
            .unwrap()
            .report_json
            .as_deref()
            .unwrap(),
    )
    .unwrap();
    let attachment = report.evidence_attachment.unwrap();
    let evidence_path = path.parent().unwrap().join(attachment.link(&report.date));

    large_corpus(&f);
    // 保留真实材料和冻结流程，将独立附件推过新的合计字节边界。
    let templates = f.app.config.config_dir.join("templates");
    fs::create_dir_all(&templates).unwrap();
    let template = SCAN_TEMPLATE_V7.replace(
        "## 采纳材料原文",
        &format!("## 采纳材料原文\n{}", "证".repeat(MAX_REPORT_BYTES / 3)),
    );
    fs::write(templates.join("daily_render_template.md"), template).unwrap();
    let mut regenerate = f.request();
    regenerate.scheduled = false;
    regenerate.regeneration_reason = Some("核验完整附件的容量".into());
    let id = regenerate.context.run_id.clone();
    assert_eq!(
        run_daily(regenerate, &f.app).unwrap_err().code,
        "PERSONAL_REPORT_TOO_LARGE"
    );
    let failed = f.app.store.get(&id).unwrap();
    assert!(failed.report_json.is_none());
    let snapshot = failed.snapshot_path.unwrap();
    assert!(snapshot.starts_with(&format!("{id}/personal-materials-")));
    let staged = f
        .app
        .processing
        .as_ref()
        .unwrap()
        .snapshots_dir()
        .join(snapshot);
    let bytes = fs::read(staged).unwrap();
    assert_eq!(
        Some(ai_daily_report::snapshots::digest(&bytes)),
        failed.snapshot_sha256
    );
    let material: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(material["plan"].is_null());
    assert!(
        material["selection"]["summary"]["selected_chars"]
            .as_u64()
            .unwrap()
            > 20_000
    );
    assert!(f.app.store.calls(&id).unwrap().is_empty());
    assert_eq!(f.sent.lock().unwrap().len(), 1);

    assert_eq!(
        f.app.store.current(&report.date).unwrap().unwrap().run_id,
        original.run_id
    );
    assert_eq!(fs::read(path).unwrap(), original.markdown.as_bytes());
    assert_eq!(
        fs::read(evidence_path).unwrap(),
        attachment.markdown.as_bytes()
    );
}

struct Interrupted;

#[test]
fn repeated_csv_headers_keep_original_rows_but_share_inherited_labels() {
    let mut f = Fixture::new();
    f.app.config.scanner.text_max_chars = Some(80_000);
    let rows = (0..400)
        .map(|i| format!("part{i},{i}\n"))
        .collect::<String>();
    let csv = format!("{}name,amount\n{rows}", "item,amount\n".repeat(128));
    f.file("ledger.csv", &csv, utc_window(f.day).unwrap().0);
    for _ in 0..2 {
        let mut request = f.request();
        request.dry_run = true;
        let result = run_daily(request, &f.app).unwrap();
        let selection: Selection = serde_json::from_str(&result.markdown).unwrap();
        let materials = &selection.materials;
        let raw = materials
            .iter()
            .map(|m| m.text.as_str())
            .collect::<String>();
        assert_eq!(raw.matches("header: item | amount").count(), 128);
        assert_eq!(raw.matches("row ").count(), 400);
        let rows: Vec<_> = materials
            .iter()
            .flat_map(|m| &m.evidence)
            .flat_map(|e| &e.ranges)
            .flat_map(|range| range.start..range.end)
            .collect();
        assert_eq!(rows, (1..=529).collect::<Vec<_>>());
        assert!(materials.len() > 1);
        for material in &materials[1..] {
            let ctx = material.source.coverage_limits["personal"]["context"]
                .as_array()
                .unwrap();
            let headers: Vec<_> = ctx
                .iter()
                .filter(|c| c["text"].as_str().unwrap().starts_with("header: "))
                .collect();
            assert_eq!(headers.len(), 2);
            assert_eq!(headers[0]["ranges"][0]["start"], 128);
            assert_eq!(headers[1]["ranges"][0]["start"], 129);
        }
    }
}

#[test]
fn repeated_headers_leave_room_for_a_fact_under_a_tight_csv_budget() {
    let mut f = Fixture::new();
    f.app.config.scanner.total_max_chars = Some(80);
    let csv = "item,amount\n".repeat(50) + "part,321\n";
    f.file("ledger.csv", &csv, utc_window(f.day).unwrap().0);
    let scan = f.app.scan(&f.request()).unwrap();
    let excerpt = scan.files[0].benchmark_excerpt();
    assert!(excerpt
        .text
        .contains("header: item | amount\nrow 50: part | 321"));
    assert!(excerpt.truncated);
    let ranges = excerpt.ranges.unwrap();
    assert_eq!(ranges.iter().map(|r| r.start).collect::<Vec<_>>(), [50, 51]);
    assert_eq!(excerpt.omitted_ranges.len(), 49);
}

#[test]
fn candidate_budget_never_labels_an_unread_file_as_broken() {
    let mut f = Fixture::new();
    f.app.config.scanner.max_candidate_files = Some(1);
    for path in ["a.md", "b.md"] {
        f.file(path, "待复核：已提交申请。", utc_window(f.day).unwrap().0);
    }
    for _ in 0..2 {
        let mut request = f.request();
        request.dry_run = true;
        let result = run_daily(request, &f.app).unwrap();
        let selection: Value = serde_json::from_str(&result.markdown).unwrap();
        let summary = &selection["summary"];
        assert_eq!(summary["observed_files"], 2);
        assert_eq!(summary["selected_files"], 1);
        assert_eq!(summary["omissions"]["budget"], 1, "{summary}");
        assert!(summary["omissions"].get("read_failed").is_none());
        let gaps = selection["gaps"].as_array().unwrap();
        assert!(gaps.iter().any(|g| g["code"] == "SCAN_FILE_BUDGET"));
        assert!(gaps.iter().all(|g| g["code"] != "SOURCE_UNAVAILABLE"));
    }
    assert!(f.sent.lock().unwrap().is_empty());
}

#[test]
fn size_policy_and_metadata_only_office_have_distinct_gaps() {
    let mut f = Fixture::new();
    f.app.config.scanner.max_file_size_mb = Some(1);
    let work = &f.app.config.paths.work_dir;
    let empty = work.join("empty.pptx");
    fs::write(&empty, include_bytes!("fixtures/office-metadata-only.pptx")).unwrap();
    let large = work.join("large.xlsx");
    File::create_new(&large)
        .unwrap()
        .set_len(1_048_577)
        .unwrap();
    let modified =
        UNIX_EPOCH + Duration::from_secs(utc_window(f.day).unwrap().0.timestamp() as u64);
    for path in [&empty, &large] {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(modified))
            .unwrap();
    }
    let mut request = f.request();
    request.dry_run = true;
    let result = run_daily(request, &f.app).unwrap();
    let selection: Value = serde_json::from_str(&result.markdown).unwrap();
    let omissions = &selection["summary"]["omissions"];
    assert_eq!(omissions["file_size_policy"], 1);
    assert_eq!(omissions["office_content_missing"], 1);
    let gaps = selection["gaps"].as_array().unwrap();
    assert!(gaps
        .iter()
        .any(|gap| gap["code"] == "OFFICE_CONTENT_MISSING"));
    assert!(gaps.iter().any(|gap| gap["code"] == "FILE_SIZE_LIMIT"
        && gap["message"].as_str().unwrap().contains("1048576")));
    assert!(f.sent.lock().unwrap().is_empty());
}

#[test]
fn reloaded_configuration_uses_the_adjacent_pdf_worker_for_daily_evidence() {
    use std::fmt::Write;
    let mut f = Fixture::new();
    install_pdf_worker(f._dir.path());
    let config = AppConfig::load_with_env(f._dir.path(), None, &BTreeMap::new()).unwrap();
    assert_eq!(
        config.pdf_worker_path,
        config
            .program_dir
            .join(worker_path::pdf_worker().file_name().unwrap())
    );
    drop(f.app);
    f.app = App::open(config, Utc::now()).unwrap();

    let sentence = "Amount: CNY 120. Status: pending approval.";
    let stream = format!("BT /F1 12 Tf 72 720 Td ({sentence}) Tj ET\n");
    let page_stream = format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len());
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>",
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        &page_stream,
    ];
    let mut pdf = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (index, object) in objects.into_iter().enumerate() {
        offsets.push(pdf.len());
        writeln!(pdf, "{} 0 obj\n{object}\nendobj", index + 1).unwrap();
    }
    let xref = pdf.len();
    pdf.push_str("xref\n0 6\n0000000000 65535 f \n");
    for offset in offsets {
        writeln!(pdf, "{offset:010} 00000 n ").unwrap();
    }
    writeln!(
        pdf,
        "trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF"
    )
    .unwrap();
    f.file("reload.pdf", &pdf, utc_window(f.day).unwrap().0);
    let mut request = f.request();
    request.dry_run = true;
    let scan = run_daily(request, &f.app).unwrap();
    assert_eq!(scan.model_calls, 0);
    let selection: ai_daily_report::reports::personal::Selection =
        serde_json::from_str(&scan.markdown).unwrap();
    let [material] = selection.materials.as_slice() else {
        panic!("expected one PDF material, got {:?}", selection.gaps);
    };
    assert_eq!(
        material.source.parser_backend.as_deref(),
        Some("rust_pdfium_v3")
    );
    assert!(material.text.contains(sentence));
    assert!(material
        .evidence
        .iter()
        .flat_map(|evidence| &evidence.ranges)
        .any(|range| {
            range.unit == daily_parsers::contract::SourceRangeUnit::PdfPage
                && (range.start, range.end) == (1, 2)
        }));
}

#[test]
fn pdf_negative_results_match_fresh_scan_cache_and_snapshot_replay() {
    use ai_daily_report::scan::{cache::CACHE_FILENAME, ScanRequest, Scanner, ScannerConfig};
    use daily_parsers::settings::{ErrorCode, ParseStatus};

    let temp = tempfile::tempdir().unwrap();
    let work_dir = temp.path().join("work");
    fs::create_dir(&work_dir).unwrap();
    let day = NaiveDate::from_ymd_opt(2026, 11, 20).unwrap();
    let stamp = UNIX_EPOCH + Duration::from_secs(utc_window(day).unwrap().0.timestamp() as u64);
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/pdf_classifier");
    let cases = [
        (
            "error_corrupt_01.pdf",
            ParseStatus::Error,
            "pdf_damaged",
            Some(ErrorCode::ParserFailed),
        ),
        (
            "error_encrypted_01.pdf",
            ParseStatus::Error,
            "pdf_protected",
            Some(ErrorCode::PdfProtected),
        ),
        (
            "no_text_blank_01.pdf",
            ParseStatus::Success,
            "pdf_window_no_text",
            None,
        ),
    ];
    for (name, ..) in cases {
        let path = work_dir.join(name);
        fs::copy(corpus.join(name), &path).unwrap();
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(stamp))
            .unwrap();
    }
    let scan_db_path = temp.path().join(CACHE_FILENAME);
    let scanner = Scanner::open(ScannerConfig {
        work_dir,
        scan_db_path: scan_db_path.clone(),
        scanner_settings: serde_json::from_value(json!({"max_workers": 1})).unwrap(),
        pdf_worker_path: worker_path::pdf_worker(),
    })
    .unwrap();
    let request = ScanRequest {
        start_date: day,
        end_date: day,
        utc_window: None,
    };
    let check = |snapshot_hit, attempts| {
        let scan = scanner.build_context(&request).unwrap();
        assert_eq!(scan.stats.snapshot_hit, snapshot_hit);
        assert_eq!(scan.stats.classify_attempt_count, attempts);
        assert_eq!(scan.files.len(), cases.len());
        for (name, status, reason, error_code) in cases {
            let file = scan
                .files
                .iter()
                .find(|file| file.relative_path == name)
                .unwrap();
            assert_eq!(file.parse_status, status, "{name}");
            assert_eq!(file.reason, Some(reason), "{name}");
            assert_eq!(file.pdf_error_code, error_code, "{name}");
        }
        scan.warnings
    };
    let cold = check(false, 3);
    assert_eq!(cold.len(), 2);
    assert_eq!(check(true, 0), cold);
    assert_eq!(
        rusqlite::Connection::open(&scan_db_path)
            .unwrap()
            .execute("DELETE FROM scan_snapshots", [])
            .unwrap(),
        1
    );
    assert_eq!(check(false, 0), cold);
}

#[test]
fn interrupted_replacement_only_finishes_the_installed_authorized_report() {
    let f = Fixture::new();
    let old = run_daily(f.request(), &f.app).unwrap();
    f.file("receipt.md", "收款120元。", utc_window(f.day).unwrap().0);
    let mut request = f.request();
    request.scheduled = false;
    request.regeneration_reason = Some("更正收款记录".into());
    let new = run_daily(request, &f.app).unwrap();
    assert_ne!(old.markdown, new.markdown);
    let store = &f.app.store;
    let path = new.output_path.unwrap();
    let conn = store.connection().unwrap();
    conn.execute("UPDATE daily_reports SET current_run_id=?1,raw_json=(SELECT report_json FROM report_runs WHERE run_id=?1) WHERE current_run_id=?2",
        [&old.run_id, &new.run_id]).unwrap();
    conn.execute("UPDATE report_runs SET phase='db_committed',status='running',finished_at=NULL WHERE run_id=?", [&new.run_id]).unwrap();
    let current = || store.current(&old.target_date).unwrap().unwrap().run_id;
    let run = || run_daily(f.request(), &f.app);
    fs::write(&path, &old.markdown).unwrap();
    let staged = store.get(&new.run_id).unwrap();
    let set_body = |source: &ai_daily_report::store::RunRecord| {
        conn.execute("UPDATE report_runs SET markdown=?,report_json=?,expected_sha256=?,quality=? WHERE run_id=?",
            rusqlite::params![source.markdown,source.report_json,source.expected_sha256,source.quality,new.run_id]).unwrap();
    };
    set_body(&store.get(&old.run_id).unwrap());
    assert_eq!(run().unwrap().run_id, old.run_id);
    assert_eq!(current(), old.run_id);
    set_body(&staged);
    assert_eq!(run().unwrap().run_id, old.run_id);
    assert_eq!(fs::read_to_string(&path).unwrap(), old.markdown);
    fs::write(&path, "external").unwrap();
    assert_eq!(run().unwrap_err().code, "OUTPUT_CONFLICT");
    assert_eq!(fs::read_to_string(&path).unwrap(), "external");
    fs::write(&path, &new.markdown).unwrap();
    let settings = f.app.config.config_dir.join("settings.yaml");
    let original = fs::read(&settings).unwrap();
    let mut restricted: Value = serde_json::from_slice(&original).unwrap();
    restricted["scanner"]["ignored_patterns"] = json!(["receipt.md"]);
    fs::write(&settings, restricted.to_string()).unwrap();
    assert_eq!(run().unwrap_err().code, "ARCHIVE_MODEL_PERMISSION_DENIED");
    assert_eq!(current(), old.run_id);
    let failed = store.get(&new.run_id).unwrap();
    assert_eq!(failed.phase, ai_daily_report::types::RunPhase::DbCommitted);
    assert_eq!(
        failed.error_code.as_deref(),
        Some("ARCHIVE_MODEL_PERMISSION_DENIED")
    );
    assert_eq!(json!(failed.status), "failed");
    assert!(failed.finished_at.is_some());
    fs::write(&settings, original).unwrap();
    let report: PersonalReport =
        serde_json::from_str(staged.report_json.as_ref().unwrap()).unwrap();
    let attachment = report.evidence_attachment.unwrap();
    let appendix = path.parent().unwrap().join(attachment.link(&report.date));
    fs::write(&appendix, "external").unwrap();
    assert_eq!(run().unwrap_err().code, "REPORT_EVIDENCE_CONFLICT");
    assert_eq!(fs::read_to_string(&appendix).unwrap(), "external");
    assert_eq!(current(), old.run_id);
    fs::remove_file(&appendix).unwrap();
    conn.execute(
        "UPDATE report_runs SET quality=NULL WHERE run_id=?",
        [&new.run_id],
    )
    .unwrap();
    assert_eq!(run().unwrap_err().code, "REPORT_NOT_STAGED");
    assert_eq!(current(), old.run_id);
    assert!(!appendix.exists());
    set_body(&staged);
    store
        .fail(&new.run_id, "OUTPUT_CONFLICT_CAPTURED", false, Utc::now())
        .unwrap();
    store.fail(&new.run_id, "OTHER", false, Utc::now()).unwrap();
    assert_eq!(run().unwrap_err().code, "OUTPUT_CONFLICT_CAPTURED");
    assert_eq!(current(), old.run_id);
    conn.execute(
        "UPDATE report_runs SET error_code=NULL WHERE run_id=?",
        [&new.run_id],
    )
    .unwrap();
    let recovered = run().unwrap();
    assert_eq!(fs::read_to_string(appendix).unwrap(), attachment.markdown);
    assert_eq!(recovered.run_id, new.run_id);
    assert_eq!(recovered.action, "repaired");
    assert_eq!(recovered.model_calls, 0);
    assert_eq!(current(), new.run_id);
    assert_eq!(run().unwrap().action, "existing");
    assert_eq!(fs::read_to_string(&path).unwrap(), new.markdown);
    assert_eq!(f.sent.lock().unwrap().len(), 1);
}

#[test]
fn retained_conflict_does_not_prevent_repair_of_a_later_publication() {
    let fixture = Fixture::new();
    let app = &fixture.app;
    let first = run_daily(fixture.request(), app).unwrap();
    let captured = fixture.request().context;
    app.store
        .create_personal(
            &captured,
            "report",
            &captured.run_id,
            Some("冲突候选"),
            captured.started_at,
        )
        .unwrap();
    app.store.connection().unwrap().execute(
        "UPDATE report_runs SET phase='db_committed',status='failed',previous_run_id=?1,error_code='OUTPUT_CONFLICT_CAPTURED' WHERE run_id=?2",
        [&first.run_id, &captured.run_id],
    ).unwrap();
    let mut request = fixture.request();
    request.scheduled = false;
    request.regeneration_reason = Some("使用当前资料重新生成".into());
    let latest = run_daily(request, app).unwrap();
    let path = latest.output_path.unwrap();
    fs::remove_file(&path).unwrap();
    let fixed = ai_daily_report::run::repair_output(app, &latest.target_date, Utc::now()).unwrap();
    assert_eq!(fixed.run_id, latest.run_id);
    assert_eq!(fs::read_to_string(path).unwrap(), latest.markdown);
    assert_eq!(
        app.store
            .get(&captured.run_id)
            .unwrap()
            .error_code
            .as_deref(),
        Some("OUTPUT_CONFLICT_CAPTURED")
    );
    assert!(fixture.sent.lock().unwrap().is_empty());
}

#[test]
fn staged_first_publication_rechecks_permissions_but_published_byte_repair_is_historical() {
    use ai_daily_report::{publish::Publisher, store::StagedReport};
    let f = Fixture::new();
    f.file("receipt.md", "收款120元。", utc_window(f.day).unwrap().0);
    let mut preview = f.request();
    preview.save = false;
    preview.scheduled = false;
    let preview = run_daily(preview, &f.app).unwrap();
    let preview = f.app.store.get(&preview.run_id).unwrap();
    let value: Value = serde_json::from_str(preview.report_json.as_deref().unwrap()).unwrap();
    let report: PersonalReport = serde_json::from_value(value.clone()).unwrap();
    let markdown = preview.markdown.unwrap();
    let mut context = f.request().context;
    context.config_fingerprint = f.app.fingerprint(false).unwrap();
    let id = &context.run_id;
    let now = Utc::now();
    f.app
        .store
        .create_personal(&context, "report", id, None, now)
        .unwrap();
    let snapshot = SnapshotRef {
        path: preview.snapshot_path.unwrap(),
        sha256: preview.snapshot_sha256.unwrap(),
    };
    f.app
        .store
        .prepare(id, &snapshot, &preview.input_fingerprint.unwrap(), &[], now)
        .unwrap();
    let path = Publisher::new(&f.app.config.paths.reports_dir, &f.app.store)
        .unwrap()
        .output_path(&context.target_date.to_string())
        .unwrap();
    let attachment = report.evidence_attachment.unwrap();
    let appendix = path.parent().unwrap().join(attachment.link(&report.date));
    f.app
        .store
        .stage_report(
            id,
            &StagedReport {
                report: &value,
                markdown: &markdown,
                output_path: path.to_str().unwrap(),
                publication_fingerprint: &ai_daily_report::snapshots::digest(markdown.as_bytes()),
            },
            now,
        )
        .unwrap();
    let settings_path = f.app.config.config_dir.join("settings.yaml");
    let original = fs::read(&settings_path).unwrap();
    let mut restricted: Value = serde_json::from_slice(&original).unwrap();
    restricted["scanner"]["ignored_patterns"] = json!(["receipt.md"]);
    fs::write(&settings_path, restricted.to_string()).unwrap();
    assert_eq!(
        run_daily(f.request(), &f.app).unwrap_err().code,
        "ARCHIVE_MODEL_PERMISSION_DENIED"
    );
    let repair = || ai_daily_report::run::repair_output(&f.app, &report.date, Utc::now());
    assert_eq!(
        repair().unwrap_err().code,
        "ARCHIVE_MODEL_PERMISSION_DENIED"
    );
    assert!(!path.exists() && !appendix.exists());
    assert!(f.app.store.current(&report.date).unwrap().is_none());
    fs::write(&settings_path, original).unwrap();
    repair().unwrap();
    fs::write(&settings_path, restricted.to_string()).unwrap();
    fs::remove_file(&path).unwrap();
    fs::remove_file(&appendix).unwrap();
    repair().unwrap();
    assert_eq!(fs::read(path).unwrap(), markdown.as_bytes());
    assert_eq!(fs::read(appendix).unwrap(), attachment.markdown.as_bytes());
    assert_eq!(f.sent.lock().unwrap().len(), 1);
}

#[test]
fn permission_revoked_after_reservation_is_a_known_failure_and_can_resume() {
    struct RevokeBeforeSend {
        settings: std::path::PathBuf,
        store: ai_daily_report::store::Store,
        run_id: String,
    }
    impl ModelTransport for RevokeBeforeSend {
        fn before_send(&self) -> Result<(), ai_daily_report::ReportError> {
            let calls = self.store.calls(&self.run_id).unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0]["status"], "reserved");
            let mut settings: Value =
                serde_json::from_slice(&fs::read(&self.settings).unwrap()).unwrap();
            settings["scanner"]["ignored_patterns"] = json!(["permission.md"]);
            fs::write(&self.settings, settings.to_string()).unwrap();
            Ok(())
        }

        fn send(&self, _: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
            panic!("permission was revoked before dispatch");
        }
    }

    let mut f = Fixture::new();
    f.file(
        "permission.md",
        "金额 120 元，审批后生效。",
        utc_window(f.day).unwrap().0,
    );
    let request = f.request();
    let id = request.context.run_id.clone();
    let settings = f.app.config.config_dir.join("settings.yaml");
    let original = fs::read(&settings).unwrap();
    f.app.transport = Box::new(RevokeBeforeSend {
        settings: settings.clone(),
        store: f.app.store.clone(),
        run_id: id.clone(),
    });
    assert_eq!(
        run_daily(request, &f.app).unwrap_err().code,
        "ARCHIVE_MODEL_PERMISSION_DENIED"
    );
    assert!(f.app.store.current(&f.day.to_string()).unwrap().is_none());
    let calls = f.app.store.calls(&id).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["status"], "failed");
    assert_eq!(calls[0]["error_code"], "ARCHIVE_MODEL_PERMISSION_DENIED");
    assert!(calls[0]["response_path"].is_null());
    assert!(f.sent.lock().unwrap().is_empty());

    fs::write(settings, original).unwrap();
    f.app.transport = Box::new(Model(f.sent.clone()));
    let result = run_daily(f.request(), &f.app).unwrap();
    assert_eq!(
        (result.run_id, result.action.as_str()),
        (id.clone(), "published")
    );
    let resumed = f.app.store.calls(&id).unwrap();
    assert_eq!(resumed.len(), 2);
    assert_eq!(resumed[0], calls[0]);
    assert_eq!(resumed[1]["status"], "succeeded");
    assert_eq!(resumed[1]["request_sha256"], calls[0]["request_sha256"]);
    assert_eq!(f.sent.lock().unwrap().len(), 1);
}

#[test]
fn frozen_format_decides_whether_missing_summary_can_publish_evidence() {
    struct MissingSummary {
        timeout: bool,
    }
    impl ModelTransport for MissingSummary {
        fn send(&self, _: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
            if self.timeout {
                Err(TransportFailure::Timeout)
            } else {
                Ok(model_response(vec![]))
            }
        }
    }
    for version in [6, 7] {
        for timeout in [false, true] {
            let mut f = Fixture::new();
            f.file(
                "source.md",
                "已登记金额 120 元。",
                utc_window(f.day).unwrap().0,
            );
            f.app.transport = Box::new(MissingSummary { timeout });
            let request = f.request();
            let id = request.context.run_id.clone();
            if version == 6 {
                f.freeze_detailed(request.context.clone());
            }
            let result = run_daily(request, &f.app);
            let current = f.app.store.current(&f.day.to_string()).unwrap();
            assert_eq!(f.app.store.calls(&id).unwrap().len(), 1);
            let code = if timeout {
                "MODEL_TIMEOUT"
            } else {
                "PERSONAL_SUMMARY_UNAVAILABLE"
            };
            if version == 7 {
                assert_eq!(result.unwrap_err().code, code);
                assert!(current.is_none());
                let failed = f.app.store.get(&id).unwrap();
                assert!(failed.snapshot_path.is_some() && failed.report_json.is_none());
                continue;
            }
            let outcome = result.unwrap();
            assert_eq!(outcome.quality, "partial");
            let report: PersonalReport =
                serde_json::from_str(&current.unwrap().report_json.unwrap()).unwrap();
            assert!(report.items.is_empty());
            assert!(report.gaps.iter().any(|gap| gap.code == code));
            assert!(report
                .evidence_attachment
                .unwrap()
                .markdown
                .contains("已登记金额 120 元。"));
        }
    }
}

#[test]
fn publication_rechecks_cited_and_supplemental_materials_after_the_model_returns() {
    struct ChangePermission {
        config: std::path::PathBuf,
        exclude: &'static str,
    }
    impl ModelTransport for ChangePermission {
        fn send(&self, bytes: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
            let request: Value = serde_json::from_slice(bytes).unwrap();
            let input: Value =
                serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
            let cited = input["sources"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["path"] == "cited.md")
                .unwrap();
            let mut settings: Value =
                serde_json::from_slice(&fs::read(&self.config).unwrap()).unwrap();
            settings["scanner"]["ignored_patterns"] = json!([self.exclude]);
            fs::write(&self.config, settings.to_string()).unwrap();
            Ok(model_response(vec![
                json!({"title":"金额已登记","text":"金额为120元。",
                "kind":"progress","statement_kind":"observed","source_ids":[cited["source_id"]]}),
            ]))
        }
    }
    for (version, exclude, preview) in [
        (6, "cited.md", false),
        (6, "supplement.md", false),
        (7, "cited.md", false),
        (7, "supplement.md", false),
        (7, "cited.md", true),
        (7, "supplement.md", true),
    ] {
        let mut f = Fixture::new();
        let start = utc_window(f.day).unwrap().0;
        f.file("cited.md", "金额为120元。", start);
        f.file("supplement.md", "内部补充材料。", start);
        let settings_path = f.app.config.config_dir.join("settings.yaml");
        let original = fs::read(&settings_path).unwrap();
        f.app.transport = Box::new(ChangePermission {
            config: settings_path.clone(),
            exclude,
        });
        let mut request = f.request();
        request.save = !preview;
        request.scheduled = !preview;
        let id = request.context.run_id.clone();
        let date = f.day.to_string();
        if version == 6 {
            f.freeze_detailed(request.context.clone());
        }
        let result = run_daily(request, &f.app);
        if version == 6 && exclude == "supplement.md" {
            let outcome = result.unwrap();
            assert_eq!(outcome.run_id, id);
            assert_eq!(outcome.quality, "partial");
            assert_eq!(outcome.model_calls, 1);
            let current = f.app.store.current(&date).unwrap().unwrap();
            let report: PersonalReport =
                serde_json::from_str(current.report_json.as_deref().unwrap()).unwrap();
            assert_eq!(report.sources.len(), 1);
            assert_eq!(report.evidence.len(), 1);
            assert!(report.evidence.contains_key(&report.sources[0].source_id));
            assert_eq!(report.sources[0].relative_path.as_deref(), Some("cited.md"));
            assert!(report
                .gaps
                .iter()
                .any(|gap| gap.code == "PUBLISH_PERMISSION_CHANGED"));
            assert!(!report
                .evidence_attachment
                .unwrap()
                .markdown
                .contains("内部补充材料"));
            continue;
        }
        assert_eq!(result.unwrap_err().code, "ARCHIVE_MODEL_PERMISSION_DENIED");
        assert!(f.app.store.current(&date).unwrap().is_none());
        let failed = f.app.store.get(&id).unwrap();
        assert!(failed.report_json.is_none());
        assert!(failed.snapshot_path.is_some());
        let calls = f.app.store.calls(&id).unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["status"], "succeeded");

        if preview {
            assert_eq!(failed.run_kind, "preview");
            continue;
        }
        fs::write(settings_path, original).unwrap();
        f.app.transport = Box::new(Interrupted);
        let outcome = run_daily(f.request(), &f.app).unwrap();
        assert_eq!(outcome.run_id, id);
        assert_eq!(outcome.action, "published");
        assert_eq!(f.app.store.calls(&id).unwrap(), calls);
        let record = f.app.store.get(&id).unwrap();
        let report: PersonalReport =
            serde_json::from_str(record.report_json.as_deref().unwrap()).unwrap();
        assert!(report
            .evidence_attachment
            .unwrap()
            .markdown
            .contains("内部补充材料"));
    }
}

#[test]
fn daily_compacts_eight_grounded_items_and_restores_full_uncited_evidence() {
    struct EchoDetails;
    impl ModelTransport for EchoDetails {
        fn send(&self, bytes: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
            let request: Value = serde_json::from_slice(bytes).unwrap();
            let input: Value =
                serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
            assert_eq!(input["max_chars"], 20_000);
            if let Some(draft) = input["draft_items"].as_array() {
                assert!(request["messages"][0]["content"]
                    .as_str()
                    .unwrap()
                    .starts_with(ai_daily_report::model::personal::COMPACT_PROMPT_V8));
                assert!(input["draft_chars"].as_u64().unwrap() > 20_000);
                let mut items = draft.clone();
                for item in &mut items {
                    let (fact, _) = item["text"].as_str().unwrap().split_once('。').unwrap();
                    item["text"] = json!(format!("{fact}。"));
                }
                return Ok(model_response(items));
            }
            assert!(request["messages"][0]["content"]
                .as_str()
                .unwrap()
                .starts_with(ai_daily_report::model::personal::SCAN_PROMPT_V9));
            let sources = input["sources"].as_array().unwrap();
            let mut items = Vec::new();
            for i in 1..=8 {
                let path = format!("项目{i}.md");
                let fact = format!(
                    "项目{i}第1批的合同预算为{}元，支付前须核对发票和实收数量。",
                    i * 100 + 1
                );
                let source = sources
                    .iter()
                    .find(|source| {
                        source["path"] == path && source["text"].as_str().unwrap().contains(&fact)
                    })
                    .unwrap_or_else(|| panic!("{path} lacks {fact}"));
                items.push(
                    json!({"title":format!("项目{i}预算待复核"),"text":fact.repeat(100),
                    "kind":"attention","statement_kind":"observed",
                    "source_ids":[source["source_id"]] }),
                );
            }
            Ok(model_response(items))
        }
    }
    let mut fixture = Fixture::new();
    fixture.app.transport = Box::new(EchoDetails);
    let start = utc_window(fixture.day).unwrap().0;
    for i in 1..=8 {
        let source: String = (1..=8)
            .map(|j| {
                format!(
                    "项目{i}第{j}批的合同预算为{}元，支付前须核对发票和实收数量。\n",
                    i * 100 + j
                )
            })
            .collect();
        fixture.file(&format!("项目{i}.md"), &source, start);
    }
    let other = "补充原文：样品需留存三十日。";
    fixture.file("补充材料.md", other, start);
    let result = run_daily(fixture.request(), &fixture.app).unwrap();
    let stored = fixture.app.store.get(&result.run_id).unwrap();
    let report: PersonalReport =
        serde_json::from_str(stored.report_json.as_deref().unwrap()).unwrap();
    assert_eq!(report.schema_version, 6);
    assert_eq!(report.items.len(), 8);
    let body = result
        .markdown
        .split_once("\n\n")
        .unwrap()
        .1
        .split_once("\n[完整依据](")
        .unwrap()
        .0;
    assert!(body.chars().count() <= 20_000);
    assert!(!result.markdown.contains(other));
    let attachment = report.evidence_attachment.as_ref().unwrap();
    assert!(attachment.markdown.contains(other));
    assert!(report.output_bytes(&result.markdown) <= MAX_REPORT_BYTES);
    for (index, item) in report.items.iter().enumerate() {
        let i = index + 1;
        assert!(item.text.contains(&format!("预算为{}元", i * 100 + 1)));
        let label = report
            .sources
            .iter()
            .position(|source| source.source_id == item.source_ids[0])
            .unwrap()
            + 1;
        assert!(body.contains(&format!("{}#s{label:03}", attachment.link(&report.date))));
        for j in 1..=8 {
            assert!(attachment
                .markdown
                .contains(&format!("项目{i}第{j}批的合同预算为{}元", i * 100 + j)));
        }
    }
    let calls = fixture.app.store.calls(&result.run_id).unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["logical_step"], "personal_summary");
    assert_eq!(calls[1]["logical_step"], "personal_summary.compact");
    assert!(calls.iter().all(|call| call["status"] == "succeeded"));
    let path = result
        .output_path
        .as_ref()
        .unwrap()
        .parent()
        .unwrap()
        .join(attachment.link(&report.date));
    fs::remove_file(&path).unwrap();
    assert_eq!(
        run_daily(fixture.request(), &fixture.app).unwrap().action,
        "existing"
    );
    assert_eq!(fs::read(path).unwrap(), attachment.markdown.as_bytes());
    assert_eq!(fixture.app.store.calls(&result.run_id).unwrap(), calls);
}

impl ModelTransport for Interrupted {
    fn prepare(&self) -> Result<(), ai_daily_report::ReportError> {
        panic!("interrupted after input freeze")
    }
    fn send(&self, _: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
        unreachable!()
    }
}

#[test]
fn office_admission_rechecks_frozen_format_before_send_and_replays_the_same_request() {
    use ai_daily_report::run::personal::PersonalInput;
    let document = include_bytes!("../../../tests/fixtures/worker_documents/modern_sample.docx");
    let mut fixture = Fixture::new();
    let name = "quarter.XLS";
    fixture.file_bytes(name, document, utc_window(fixture.day).unwrap().0);
    let request = fixture.request();
    let id = request.context.run_id.clone();
    fixture.app.transport = Box::new(Interrupted);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_daily(request, &fixture.app)
    }))
    .is_err());
    let record = fixture.app.store.get(&id).unwrap();
    let root = fixture.app.processing.as_ref().unwrap().snapshots_dir();
    let path = root.join(record.snapshot_path.unwrap());
    let bytes = fs::read(&path).unwrap();
    let frozen: PersonalInput = serde_json::from_slice(&bytes).unwrap();
    let hash = ai_daily_report::snapshots::digest(document);
    assert!(!frozen.selection.materials.is_empty());
    for material in &frozen.selection.materials {
        let source = &material.source;
        assert_eq!(source.relative_path.as_deref(), Some(name));
        assert_eq!(source.extension.as_deref(), Some(".xls"));
        assert_eq!(
            source.parser_backend.as_deref(),
            Some("rust_office_oxide_v2")
        );
        assert_eq!(
            source.worker_lane.as_deref(),
            Some("rust_office_in_process")
        );
        assert_eq!(source.content_sha256.as_ref(), Some(&hash));
        assert_eq!(
            source.coverage_limits["evidence_audit"]["detected_format"],
            "docx"
        );
        assert_eq!(material.evidence[0].raw_sha256, hash);
    }
    let plan = frozen.plan.unwrap();
    let sent = fixture.sent.clone();
    fixture.app.transport = Box::new(LegacyModel {
        request: plan.bytes().unwrap(),
        sent: sent.clone(),
    });
    let settings = fixture.app.config.config_dir.join("settings.yaml");
    let original = fs::read(&settings).unwrap();
    let mut changed: Value = serde_json::from_slice(&original).unwrap();
    changed["scanner"] = json!({"allowed_extensions": [".xls"]});
    fs::write(&settings, changed.to_string()).unwrap();
    fs::remove_file(fixture.app.config.paths.work_dir.join(name)).unwrap();
    let denied = run_daily(fixture.request(), &fixture.app).unwrap_err();
    assert_eq!(denied.code, "ARCHIVE_MODEL_PERMISSION_DENIED");
    assert!(sent.lock().unwrap().is_empty());
    assert!(fixture.app.store.calls(&id).unwrap().is_empty());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    fs::write(settings, original).unwrap();
    let published = run_daily(fixture.request(), &fixture.app).unwrap();
    assert_eq!(published.run_id, id);
    assert_eq!(published.action, "published");
    assert_eq!(fixture.cached_observations(), 1);
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 1);
    let sources = messages[0]["sources"].as_array().unwrap();
    assert!(sources.iter().all(|source| source["path"] == name));
    assert!(sources.iter().any(|source| source["text"]
        .as_str()
        .unwrap()
        .contains("Rust DOCX worker content")));
    let stored = fixture.app.store.get(&id).unwrap();
    let report: PersonalReport =
        serde_json::from_str(stored.report_json.as_deref().unwrap()).unwrap();
    assert!(report.sources.iter().all(|source| {
        source.parser_backend.as_deref() == Some("rust_office_oxide_v2")
            && source.content_sha256.as_ref() == Some(&hash)
    }));
    let attachment = report.evidence_attachment.unwrap().markdown;
    assert!(attachment.contains(name) && attachment.contains("Rust DOCX worker content"));
}

#[test]
fn office_admission_denies_original_path_outside_model_scope() {
    let mut fixture = Fixture::new();
    fixture.app.config.archive.allow_work_dir_for_model = false;
    fixture.file_bytes(
        "denied.xls",
        include_bytes!("../../../tests/fixtures/worker_documents/modern_sample.docx"),
        utc_window(fixture.day).unwrap().0,
    );
    let mut request = fixture.request();
    request.dry_run = true;
    let result = run_daily(request, &fixture.app).unwrap();
    let selection: Value = serde_json::from_str(&result.markdown).unwrap();
    assert_eq!(selection["summary"]["omissions"]["out_of_scope"], 1);
    assert_eq!(selection["materials"], json!([]));
    assert!(fixture.sent.lock().unwrap().is_empty());
}

#[test]
fn interrupted_scan_resumes_frozen_content_after_source_changes() {
    let mut f = Fixture::new();
    let start = utc_window(f.day).unwrap().0;
    let original = "金额 120 元。满足条件后生效；责任人与截止日期待确认。";
    f.file("work.md", original, start);
    f.app.transport = Box::new(Interrupted);
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_daily(
            f.request(),
            &f.app
        )))
        .is_err()
    );
    let scans = f.cached_observations();
    f.file("work.md", "changed later", Utc::now());
    f.app.transport = Box::new(Model(f.sent.clone()));
    let result = run_daily(f.request(), &f.app).unwrap();
    assert_eq!(result.action, "published");
    assert_eq!(f.cached_observations(), scans);
    assert!(f.sent.lock().unwrap()[0]["sources"][0]["text"]
        .as_str()
        .unwrap()
        .replace('\n', "")
        .ends_with(original));
}

struct LegacyModel {
    request: Vec<u8>,
    sent: Arc<Mutex<Vec<Value>>>,
}

impl ModelTransport for LegacyModel {
    fn send(&self, bytes: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
        assert_eq!(bytes, self.request);
        let request: Value = serde_json::from_slice(bytes).unwrap();
        let input: Value =
            serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
        let id = input["sources"][0]["source_id"].clone();
        self.sent.lock().unwrap().push(input);
        Ok(model_response(vec![json!({
            "title":"金额待确认","text":"金额 120 元，满足条件后生效。",
            "kind":"attention","statement_kind":"observed","source_ids":[id]
        })]))
    }
}

fn reject_detailed_mismatch(revoke_second: bool, change_outer: impl FnOnce(&mut Selection)) {
    let mut fixture = Fixture::new();
    let start = utc_window(fixture.day).unwrap().0;
    fixture.file("one.md", "甲方案金额 120 元，待确认。", start);
    fixture.file("two.md", "乙方案金额 120 元，待确认。", start);
    let context = fixture.request().context;
    let id = context.run_id.clone();
    let date = fixture.day.to_string();
    let (snapshots, reference, plan) = fixture.freeze_detailed_with(context, change_outer);
    let planned = plan.target["selection"]["materials"].as_array().unwrap();
    assert_eq!(planned.len(), 2);
    if revoke_second {
        let source = &planned[1]["source"];
        let config = &fixture.app.config;
        let path = config.config_dir.join("settings.yaml");
        let mut settings: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        settings["scanner"]["ignored_patterns"] = json!([source["relative_path"]]);
        fs::write(path, settings.to_string()).unwrap();
        let active = AppConfig::load_with_env(fixture._dir.path(), None, &BTreeMap::new()).unwrap();
        let file = Path::new(
            source["coverage_limits"]["personal"]["absolute_path"]
                .as_str()
                .unwrap(),
        );
        assert!(ai_daily_report::evidence::permitted(config, file));
        assert!(!ai_daily_report::evidence::permitted(&active, file));
    }
    fixture.app.transport = Box::new(LegacyModel {
        request: plan.bytes().unwrap(),
        sent: fixture.sent.clone(),
    });
    let before = snapshots.read_bytes(&reference).unwrap();
    let result = run_daily(fixture.request(), &fixture.app);
    let store = &fixture.app.store;
    let run = store.get(&id).unwrap();
    let calls = store.calls(&id).unwrap();
    let counted = store.personal_calls(&run.scope_id, &date).unwrap();
    let sent = fixture.sent.lock().unwrap().len();
    let published = store.current(&date).unwrap().is_some();
    assert_eq!(
        result.as_ref().err().map(|error| error.code),
        Some("SNAPSHOT_CONTEXT_MISMATCH"),
        "calls={}, counted={counted}, sent={sent}, published={published}",
        calls.len()
    );
    assert_eq!((calls.len(), counted, sent), (0, 0, 0));
    assert!(!published && run.report_json.is_none() && run.markdown.is_none());
    let output_month = fixture.app.config.paths.reports_dir.join(&date[..7]);
    assert!(!output_month.exists());
    assert_eq!(snapshots.read_bytes(&reference).unwrap(), before);
}

#[test]
fn frozen_detailed_rejects_missing_revoked_source() {
    reject_detailed_mismatch(true, |outer| {
        let missing = outer.materials.remove(1);
        outer.summary.selected_chars -= missing.source.excerpt_chars;
        outer.summary.selected_files -= 1;
    });
}

#[test]
fn frozen_detailed_rejects_same_id_with_different_permission_path() {
    reject_detailed_mismatch(true, |outer| {
        let allowed =
            outer.materials[0].source.coverage_limits["personal"]["absolute_path"].clone();
        outer.materials[1].source.coverage_limits["personal"]["absolute_path"] = allowed;
    });
}

#[test]
fn frozen_detailed_rejects_same_id_with_different_text() {
    reject_detailed_mismatch(false, |outer| {
        let material = &mut outer.materials[1];
        material.text = material.text.replace("120", "350");
        let hash = ai_daily_report::snapshots::digest(material.text.as_bytes());
        material.source.excerpt_sha256 = hash.clone();
        material.source.content_sha256 = Some(hash.clone());
        let evidence = &mut material.evidence[0];
        evidence.quote = material.text.clone();
        evidence.quote_sha256 = hash.clone();
        evidence.unit_sha256 = hash.clone();
        evidence.version_id = format!("scan-content:{hash}");
        evidence.unit_id = format!("scan-excerpt:{hash}");
        evidence.raw_sha256 = hash;
    });
}

#[test]
fn frozen_detailed_rejects_same_source_with_different_evidence_range() {
    reject_detailed_mismatch(false, |outer| {
        let range = &mut outer.materials[1].evidence[0].ranges[0];
        assert!(range.end > range.start + 1);
        range.end -= 1;
    });
}

#[test]
fn frozen_detailed_accepts_a_strict_subset_and_keeps_supplemental_evidence() {
    let mut fixture = Fixture::new();
    fixture.app.config.llm.max_request_utf8_bytes = 4400;
    let start = utc_window(fixture.day).unwrap().0;
    fixture.file("short.md", "金额 120 元，待确认。", start);
    fixture.file("long.md", &"补".repeat(500), start);
    let context = fixture.request().context;
    let id = context.run_id.clone();
    let (snapshots, reference, plan) = fixture.freeze_detailed(context);
    let frozen = snapshots.read(&reference).unwrap();
    let outer = frozen["selection"]["materials"].as_array().unwrap();
    let planned = plan.target["selection"]["materials"].as_array().unwrap();
    assert_eq!((outer.len(), planned.len()), (2, 1));
    assert!(outer.contains(&planned[0]));
    assert_eq!(planned[0]["source"]["relative_path"], "short.md");
    fixture.app.transport = Box::new(LegacyModel {
        request: plan.bytes().unwrap(),
        sent: fixture.sent.clone(),
    });
    let outcome = run_daily(fixture.request(), &fixture.app).unwrap();
    assert_eq!(outcome.run_id, id);
    assert_eq!(outcome.action, "published");
    assert_eq!(fixture.sent.lock().unwrap().len(), 1);
    let run = fixture.app.store.get(&id).unwrap();
    let report: PersonalReport = serde_json::from_str(run.report_json.as_deref().unwrap()).unwrap();
    assert_eq!(report.sources.len(), 2);
    let attachment = report.evidence_attachment.unwrap();
    assert!(attachment.markdown.contains(&"补".repeat(500)));
}

#[test]
fn legacy_scan_cap_resumes_saved_response_with_same_yaml_and_rejects_other_changes() {
    use ai_daily_report::{model::ModelRunner, run::personal::PersonalInput};
    use std::time::Instant;

    for (configured, old_limit) in [
        (None, 18_000),
        (Some(50_000), 18_000),
        (Some(500_000), 180_000),
    ] {
        let mut f = Fixture::new();
        let settings_path = f.app.config.config_dir.join("settings.yaml");
        let mut settings: Value =
            serde_json::from_slice(&fs::read(&settings_path).unwrap()).unwrap();
        if let Some(chars) = configured {
            settings["scanner"]["total_max_chars"] = json!(chars);
        }
        fs::write(&settings_path, settings.to_string()).unwrap();
        let yaml = fs::read(&settings_path).unwrap();
        f.app.config = AppConfig::load_with_env(f._dir.path(), None, &BTreeMap::new()).unwrap();
        f.app.config.scanner.total_max_chars = Some(old_limit);
        f.app.config.scanner.max_workers = Some(1);
        let original = "金额 120 元。满足条件后生效；责任人与截止日期待确认。";
        f.file("work.md", original, utc_window(f.day).unwrap().0);
        let context = f.request().context;
        let id = context.run_id.clone();
        let (snapshots, input_ref, plan) = f.freeze_detailed(context);
        let run = f.app.store.get(&id).unwrap();
        let frozen_bytes = snapshots.read_bytes(&input_ref).unwrap();
        let input: PersonalInput =
            serde_json::from_value(snapshots.read(&input_ref).unwrap()).unwrap();
        assert_eq!(input.version, 6);
        let model = LegacyModel {
            request: plan.bytes().unwrap(),
            sent: f.sent.clone(),
        };
        let started = Instant::now();
        let saved = ModelRunner {
            store: &f.app.store,
            snapshots: &snapshots,
            transport: &model,
            llm: &f.app.config.llm,
            allow_new_calls: true,
            run_id: &run.run_id,
            started_at: Utc::now(),
            started,
            deadline: started + Duration::from_secs(60),
        }
        .execute(input.plan.as_ref().unwrap())
        .unwrap();
        assert!(!saved.reused);
        let calls = f.app.store.calls(&run.run_id).unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["status"], "succeeded");

        let config = AppConfig::load_with_env(f._dir.path(), None, &BTreeMap::new()).unwrap();
        assert_eq!(
            config.scanner.total_max_chars,
            Some(configured.unwrap_or(MAX_FILE_CHARS as u64))
        );
        assert_ne!(config.fingerprint(false).unwrap(), run.config_fingerprint);
        assert!(config
            .matches_personal_fingerprint(&run.config_fingerprint, false)
            .unwrap());
        assert!(config
            .matches_personal_fingerprint(&input.recovery_fingerprint, true)
            .unwrap());
        let Fixture {
            _dir,
            app,
            day,
            sent,
        } = f;
        drop(app);
        let mut f = Fixture {
            app: App::open(config, Utc::now()).unwrap(),
            _dir,
            day,
            sent,
        };
        f.app.transport = Box::new(Interrupted);
        let unchanged = f.app.config.clone();
        let mut restricted = unchanged.clone();
        restricted.scanner.excluded_dirs = Some(vec![unchanged
            .paths
            .work_dir
            .to_string_lossy()
            .into_owned()]);
        assert!(!ai_daily_report::evidence::permitted(
            &restricted,
            &unchanged.paths.work_dir.join("work.md")
        ));
        let mut different_model = unchanged.clone();
        different_model.llm.model_id.push_str("-changed");
        let mut different_path = unchanged.clone();
        different_path.paths.work_dir = different_path.paths.work_dir.join("other-work");
        for changed in [restricted, different_model, different_path] {
            f.app.config = changed;
            assert_eq!(
                run_daily(f.request(), &f.app).unwrap_err().code,
                "SNAPSHOT_CONTEXT_MISMATCH"
            );
        }
        f.app.config = unchanged;
        let scans = f.cached_observations();
        fs::rename(
            &f.app.config.paths.work_dir,
            f.app.config.paths.work_dir.with_file_name("offline-work"),
        )
        .unwrap();
        let mut log = ai_daily_report::run::personal::LogContext::default();
        let result = log.run_report(f.request(), &f.app).unwrap();
        assert_eq!(result.action, "published");
        assert_eq!(result.run_id, run.run_id);
        assert_eq!(log.run_id.as_deref(), Some(result.run_id.as_str()));
        assert_eq!(result.model_calls, 1);
        assert_eq!(log.prior_model_calls, result.model_calls);
        assert_eq!(f.cached_observations(), scans);
        assert_eq!(f.sent.lock().unwrap().len(), 1);
        assert_eq!(f.app.store.calls(&run.run_id).unwrap(), calls);
        assert_eq!(snapshots.read_bytes(&input_ref).unwrap(), frozen_bytes);
        assert_eq!(fs::read(&settings_path).unwrap(), yaml);
        let stored = f.app.store.get(&result.run_id).unwrap();
        assert_eq!(stored.config_fingerprint, run.config_fingerprint);
        let report: PersonalReport =
            serde_json::from_str(stored.report_json.as_deref().unwrap()).unwrap();
        assert_eq!(report.schema_version, 6);
        assert!(result.markdown.contains("今日概览"));
        assert!(!report.items.is_empty());
        assert_eq!(
            report.evidence.values().next().unwrap()[0].quote,
            input.selection.materials[0].text
        );
        let attachment = report.evidence_attachment.unwrap();
        for sentence in original.split('。').filter(|part| !part.is_empty()) {
            assert!(attachment.markdown.contains(sentence));
        }
    }
}

#[test]
fn personal_scan_plan_has_one_daily_trigger_and_no_background_recovery() {
    let f = Fixture::new();
    fs::write(
        f.app.config.program_dir.join("ai-daily-report.exe"),
        "fixture",
    )
    .unwrap();
    let plan = operations::task_plan(&f.app.config, "S-1-5-21-123", Utc::now()).unwrap();
    let xml = plan["xml"].as_str().unwrap();
    assert_eq!(xml.matches("<CalendarTrigger").count(), 1);
    assert!(xml.contains("T09:00:00+08:00"));
    assert!(!xml.contains("LogonTrigger"));
    assert!(!xml.contains("RestartOnFailure"));
    assert!(xml.contains("<StartWhenAvailable>true</StartWhenAvailable>"));
    for kind in ["collect", "parse"] {
        assert_eq!(
            operations::task_plan_kind(&f.app.config, "S-1-5-21-123", Utc::now(), kind)
                .unwrap_err()
                .code,
            "TASK_KIND_INVALID"
        );
    }
}

#[test]
fn material_checkpoint_resumes_before_selection_and_replays_the_committed_request() {
    use ai_daily_report::{
        infra::json::{digest, fingerprint},
        run::personal::PersonalInput,
        store::{RunRecord, Store},
        types::RunPhase,
    };
    use std::path::PathBuf;

    fn saved_input(root: &Path, run: &RunRecord) -> (Vec<u8>, PersonalInput) {
        let bytes = fs::read(root.join(run.snapshot_path.as_ref().unwrap())).unwrap();
        assert_eq!(digest(&bytes), *run.snapshot_sha256.as_ref().unwrap());
        let input: PersonalInput = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            Some(&input.input_fingerprint),
            run.input_fingerprint.as_ref()
        );
        (bytes, input)
    }

    struct CheckBeforeSend {
        store: Store,
        root: PathBuf,
        id: String,
        sent: Arc<Mutex<Vec<Value>>>,
    }
    impl ModelTransport for CheckBeforeSend {
        fn send(&self, bytes: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
            let run = self.store.get(&self.id).unwrap();
            assert_eq!(run.phase, RunPhase::Generating);
            let (_, input) = saved_input(&self.root, &run);
            let plan = input.plan.unwrap();
            assert_eq!(plan.bytes().unwrap(), bytes);
            let calls = self.store.calls(&self.id).unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0]["status"], "reserved");
            assert_eq!(
                calls[0]["request_fingerprint"],
                fingerprint(&json!({
                    "generation_id":run.generation_id, "config_fingerprint":run.config_fingerprint,
                    "plan_sha256":plan.identity().unwrap(), "request_sha256":digest(bytes),
                }))
                .unwrap()
            );
            assert_eq!(
                fs::read(self.root.join(calls[0]["request_path"].as_str().unwrap())).unwrap(),
                bytes
            );
            let payload: Value =
                serde_json::from_str(plan.request["messages"][1]["content"].as_str().unwrap())
                    .unwrap();
            let file = payload["sources"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["path"] == "work.md")
                .unwrap();
            let output = json!({"schema_version":5,"items":[{
                "title":"金额待审批","text":"金额 120 元，条件满足后生效。","kind":"attention",
                "statement_kind":"observed","source_ids":[file["source_id"]]
            }]});
            self.sent.lock().unwrap().push(payload);
            Ok(HttpResponse { status:200, body:serde_json::to_vec(
                &json!({"choices":[{"finish_reason":"stop","message":{"content":output.to_string()}}]})
            ).unwrap() })
        }
    }

    let f = Fixture::new();
    let original = "金额 120 元，条件满足后生效。";
    f.file("work.md", original, utc_window(f.day).unwrap().0);
    let mut request = f.request();
    request.input = "原始用户附注。".into();
    let id = request.context.run_id.clone();
    let root = f.app.processing.as_ref().unwrap().snapshots_dir();
    // Stop the real report at its first durable prepared state, before its planner can run.
    let conn = f.app.store.connection().unwrap();
    conn.execute_batch(
        "CREATE TRIGGER stop_before_selection AFTER UPDATE OF phase ON report_runs
         WHEN OLD.phase='scanning' AND NEW.phase='prepared' BEGIN
           UPDATE report_runs SET status='failed' WHERE run_id=NEW.run_id;
         END;",
    )
    .unwrap();
    assert_eq!(
        run_daily(request, &f.app).unwrap_err().code,
        "RUN_PHASE_INVALID"
    );
    conn.execute_batch("DROP TRIGGER stop_before_selection")
        .unwrap();
    let materials = f
        .app
        .store
        .pending(Some(&f.day.to_string()))
        .unwrap()
        .remove(0);
    assert_eq!(materials.run_id, id);
    assert_eq!(materials.phase, RunPhase::Prepared);
    assert_eq!(f.cached_observations(), 1);
    let path = root.join(materials.snapshot_path.as_ref().unwrap());
    let (original_bytes, observation) = saved_input(&root, &materials);
    assert!(observation.plan.is_none());
    assert_eq!(fs::read_dir(root.join(&id)).unwrap().count(), 1);
    assert!(f.app.store.calls(&id).unwrap().is_empty());
    assert_eq!(observation.selection.materials.len(), 2);
    let file = observation
        .selection
        .materials
        .iter()
        .find(|m| m.source.source_kind == "file")
        .unwrap();
    assert!(file.text.contains(original));
    assert!(!file.evidence[0].ranges.is_empty());
    let sources: i64 = conn
        .query_row(
            "SELECT count(*) FROM report_run_sources WHERE run_id=?",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sources as usize, observation.selection.materials.len());
    let health = health::check(&f.app.config, f.day, Utc::now()).unwrap();
    assert!(health
        .checks
        .iter()
        .any(|c| c.code == "RUN_ATTENTION" && c.evidence["pending"] == 1));

    f.file("work.md", "改写后的内容。", utc_window(f.day).unwrap().0);
    install_pdf_worker(f._dir.path());
    let Fixture {
        _dir,
        app,
        day,
        sent,
    } = f;
    let config = AppConfig::load_with_env(
        _dir.path(),
        None,
        &BTreeMap::from([("DEEPSEEK_API_KEY".into(), "synthetic-key".into())]),
    )
    .unwrap();
    assert_eq!(
        config.pdf_worker_path,
        config
            .program_dir
            .join(worker_path::pdf_worker().file_name().unwrap())
    );
    drop(app);
    let mut f = Fixture {
        app: App::open(config, Utc::now()).unwrap(),
        _dir,
        day,
        sent,
    };
    f.app.store.resume(&id, Utc::now()).unwrap();
    let health = health::check(&f.app.config, f.day, Utc::now()).unwrap();
    assert!(health
        .checks
        .iter()
        .any(|c| c.code == "REPORT_IN_PROGRESS" && c.level == "ok"));
    assert!(health.checks.iter().any(|c| c.code == "RUN_ATTENTION"
        && c.evidence["active"] == 1
        && c.evidence["pending"] == 0));
    let historical = health
        .checks
        .iter()
        .find(|c| c.code == "HISTORICAL_REPORT_ATTENTION")
        .unwrap();
    let templates = f._dir.path().join("templates");
    fs::create_dir(&templates).unwrap();
    for (name, body) in operations::TEMPLATES {
        fs::write(templates.join(name), body).unwrap();
    }
    let doctor = operations::doctor(&f.app, false, Utc::now()).unwrap();
    assert_eq!(doctor["status"], "ok");
    assert_eq!(doctor["model"]["calls"], 0);
    fs::rename(
        &f.app.config.paths.work_dir,
        f._dir.path().join("offline-work"),
    )
    .unwrap();
    let context_limit = f.app.config.llm.context_window_tokens;
    f.app.config.llm.context_window_tokens = Some(64_000);
    assert_eq!(
        run_daily(f.request(), &f.app).unwrap_err().code,
        "RECOVERY_CONFIG_CHANGED"
    );
    assert_eq!(
        saved_input(&root, &f.app.store.get(&id).unwrap()).0,
        original_bytes
    );
    f.app.config.llm.context_window_tokens = context_limit;
    let quota = &f.app.processing.as_ref().unwrap().quota;
    let reservation = quota.reserve(quota.available_bytes().unwrap()).unwrap();
    assert_eq!(
        run_daily(f.request(), &f.app).unwrap_err().code,
        "PROCESSING_CACHE_FULL"
    );
    assert_eq!(
        saved_input(&root, &f.app.store.get(&id).unwrap()).0,
        original_bytes
    );
    assert!(f.app.store.calls(&id).unwrap().is_empty());
    drop(reservation);

    // Interrupt after the answer is saved, while the final input and call are still recoverable.
    conn.execute_batch(
        "CREATE TRIGGER stop_before_publish BEFORE UPDATE OF phase ON report_runs
         WHEN NEW.phase='db_committed' BEGIN SELECT RAISE(ABORT,'test interruption'); END;",
    )
    .unwrap();
    f.app.transport = Box::new(CheckBeforeSend {
        store: f.app.store.clone(),
        root: root.clone(),
        id: id.clone(),
        sent: f.sent.clone(),
    });
    assert_eq!(
        run_daily(f.request(), &f.app).unwrap_err().code,
        "REPORT_DATABASE_FAILED"
    );
    conn.execute_batch("DROP TRIGGER stop_before_publish")
        .unwrap();
    assert_eq!(f.cached_observations(), 1);
    assert!(!path.exists());
    let planned = f.app.store.get(&id).unwrap();
    let (planned_bytes, input) = saved_input(&root, &planned);
    assert_eq!(
        json!(input.selection.materials),
        json!(observation.selection.materials)
    );
    assert_eq!(planned.generation_id, materials.generation_id);
    assert_eq!(planned.config_fingerprint, materials.config_fingerprint);
    let sent = f.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    let payload = sent[0]["sources"].to_string();
    assert!(payload.contains(original) && payload.contains("原始用户附注"));
    assert!(!payload.contains("改写后的内容"));
    drop(sent);
    let calls = f.app.store.calls(&id).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["status"], "succeeded");
    let response = root.join(calls[0]["response_path"].as_str().unwrap());
    let response_bytes = fs::read(&response).unwrap();
    f.app.transport = Box::new(Interrupted);
    let (first, second) = (f.request(), f.request());
    std::thread::scope(|scope| {
        let other = scope.spawn(|| run_daily(second, &f.app).unwrap());
        let one = run_daily(first, &f.app).unwrap();
        let two = other.join().unwrap();
        assert_eq!((&one.run_id, &two.run_id), (&id, &id));
        let mut actions = [one.action, two.action];
        actions.sort();
        assert_eq!(actions, ["existing", "published"]);
    });
    assert_eq!(f.cached_observations(), 1);
    assert_eq!(f.app.store.calls(&id).unwrap(), calls);
    assert_eq!(
        saved_input(&root, &f.app.store.get(&id).unwrap()).0,
        planned_bytes
    );
    assert_eq!(fs::read(response).unwrap(), response_bytes);
    assert_eq!(historical.level, "ok", "{}", historical.evidence);
}

#[test]
fn failed_plan_swap_keeps_the_material_reference_and_both_files_expire() {
    use ai_daily_report::{
        processing_cache::{ProcessingSession, CONTROL_BYTES, MAX_BYTES, RETENTION_DAYS},
        snapshots::digest,
    };
    let f = Fixture::new();
    f.file(
        "original.md",
        "待核实的金额为 120 元。",
        utc_window(f.day).unwrap().0,
    );
    let request = f.request();
    let id = request.context.run_id.clone();
    let conn = f.app.store.connection().unwrap();
    conn.execute_batch(
        "CREATE TRIGGER stop_plan_swap BEFORE UPDATE OF snapshot_path ON report_runs
         WHEN OLD.phase='prepared' BEGIN SELECT RAISE(ABORT,'test interruption'); END;",
    )
    .unwrap();
    assert_eq!(
        run_daily(request, &f.app).unwrap_err().code,
        "REPORT_DATABASE_FAILED"
    );
    conn.execute_batch("DROP TRIGGER stop_plan_swap").unwrap();
    let run = f.app.store.get(&id).unwrap();
    let session = f.app.processing.as_ref().unwrap();
    let cache = &session.quota.root;
    let competing = ProcessingSession::at(
        cache,
        Utc::now(),
        std::time::Instant::now() + Duration::from_secs(3),
        MAX_BYTES,
        CONTROL_BYTES,
        Duration::ZERO,
    );
    assert!(matches!(competing, Err(e) if e.code == "REPORT_ALREADY_RUNNING"));
    let root = session.snapshots_dir();
    let files: Vec<_> = fs::read_dir(root.join(&id))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(files.len(), 2);
    let ledger: Value =
        serde_json::from_slice(&fs::read(cache.join(".cache-ledger.json")).unwrap()).unwrap();
    for path in &files {
        let key = path
            .strip_prefix(cache)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        assert_eq!(ledger[&key]["pending"], false);
    }
    let path = run.snapshot_path.as_ref().unwrap();
    assert!(path.starts_with(&format!("{id}/personal-materials-")));
    let material = fs::read(root.join(path)).unwrap();
    assert_eq!(Some(digest(&material)), run.snapshot_sha256);
    assert!(serde_json::from_slice::<Value>(&material).unwrap()["plan"].is_null());
    assert!(f.app.store.calls(&id).unwrap().is_empty());
    assert_eq!(f.cached_observations(), 1);
    let config = f.app.config.clone();
    drop(f.app);
    let expired = App::open(
        config,
        Utc::now() + chrono::Duration::days(RETENTION_DAYS + 1),
    )
    .unwrap();
    assert!(files.iter().all(|file| !file.exists()));
    assert!(expired.store.get(&id).unwrap().snapshot_path.is_none());
}

#[test]
fn csv_blank_tail_cannot_replace_the_amount_in_the_daily_budget() {
    let expected = "row 1: 单位 | 万元\nheader: 项目 | 金额\nrow 4: 甲 | 12";
    assert_eq!(expected.chars().count(), 44);
    for limit in [44, 57, 128, 6_000] {
        let mut f = Fixture::new();
        let scanner = &mut f.app.config.scanner;
        scanner.text_max_chars = Some(limit);
        scanner.text_excerpt_max_chars = Some(limit);
        scanner.total_max_chars = Some(44);
        f.file(
            "amounts.csv",
            "项目,金额\r\n单位,万元\r\n\r\n项目,金额\r\n甲,12\r\n\r\n",
            utc_window(f.day).unwrap().0,
        );
        for cached in [false, true] {
            let mut request = f.request();
            request.dry_run = true;
            let outcome = run_daily(request, &f.app).unwrap();
            assert_eq!(outcome.model_calls, 0);
            let selection: Selection = serde_json::from_str(&outcome.markdown).unwrap();
            assert_eq!(selection.summary.selected_chars, 44);
            assert_eq!(selection.materials.len(), 1);
            let material = &selection.materials[0];
            assert_eq!(material.text, expected, "limit={limit}, cached={cached}");
            let ranges = &material.evidence[0].ranges;
            assert_eq!(
                ranges.iter().map(|r| r.start).collect::<Vec<_>>(),
                [2, 4, 5]
            );
        }
        let replay = f.app.scan(&f.request()).unwrap();
        assert!(replay.stats.snapshot_hit);
        assert_eq!(replay.stats.parse_attempt_count, 0);
        assert_eq!(replay.files[0].benchmark_excerpt().text, expected);
        assert!(f.sent.lock().unwrap().is_empty());
    }
}

#[test]
fn csv_blank_only_files_do_not_enter_daily_materials() {
    let f = Fixture::new();
    let start = utc_window(f.day).unwrap().0;
    f.file("blank.csv", "\r\n,,\r\n ,\"  \"\r\n", start);
    f.file("headers.csv", "项目,金额\n单位,万元\n\n,\n", start);
    let mut request = f.request();
    request.dry_run = true;
    let outcome = run_daily(request, &f.app).unwrap();
    let selection: Selection = serde_json::from_str(&outcome.markdown).unwrap();
    assert_eq!(selection.summary.inspected_files, 2);
    assert_eq!(selection.summary.selected_files, 0);
    assert_eq!(selection.summary.selected_chars, 0);
    assert!(selection.materials.is_empty());
    assert_eq!(outcome.model_calls, 0);
    assert!(f.sent.lock().unwrap().is_empty());
}
