#[path = "support/model_mock.rs"]
mod model_mock;

use ai_daily_report::{
    config::AppConfig,
    infra::json::fingerprint,
    model::{
        personal::{generate, prepare_detailed_scan, PersonalOutput},
        transport::{HttpResponse, ModelTransport, TransportFailure},
        ModelRunner,
    },
    reports::personal::DETAILED_SCAN_TEMPLATE,
    run::personal::PersonalInput,
    snapshots::{digest, SnapshotRef, SnapshotStore},
    store::Store,
};
use chrono::Utc;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

fn replay_config(root: &Path, llm: &Value) -> AppConfig {
    fs::create_dir(root.join("config")).unwrap();
    fs::create_dir(root.join("work")).unwrap();
    fs::write(
        root.join("config/settings.yaml"),
        json!({"paths":{"work_dir":"work"}, "llm":llm}).to_string(),
    )
    .unwrap();
    AppConfig::load_with_env(root, None, &BTreeMap::new()).unwrap()
}

#[test]
fn v6_input_with_v7_plan_preserves_request_body_and_attachment_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let config = replay_config(
        directory.path(),
        &json!({"model_id":"offline-fixture", "temperature":0.2, "max_tokens":4096,
                "context_window_tokens":128000, "verified_max_output_tokens":8192}),
    );
    let mut seed: PersonalInput =
        serde_json::from_str(include_str!("fixtures/retired/input-v5.json")).unwrap();
    seed.context.config_fingerprint = config.fingerprint(false).unwrap();
    let plan = prepare_detailed_scan(&config.llm, &seed.context, &seed.selection).unwrap();
    let mut frozen = json!({
        "version":6, "context":seed.context, "selection":seed.selection,
        "plan":plan, "template":DETAILED_SCAN_TEMPLATE,
    });
    frozen["input_fingerprint"] = json!(fingerprint(&frozen).unwrap());
    frozen["recovery_fingerprint"] = json!(config.fingerprint(true).unwrap());
    let input: PersonalInput = serde_json::from_value(frozen).unwrap();
    let plan = input.plan.as_ref().unwrap();
    assert_eq!((input.version, plan.version), (6, 7));
    assert_eq!(plan.target["summary_prompt_version"], 8);
    plan.validate(&config.llm).unwrap();
    assert_eq!(plan.output_capacity_bytes, 1_000_000);
    for (prompt, capacity) in [(9, 1_000_000), (8, 10_000_000), (8, 999_999)] {
        let mut changed = plan.clone();
        changed.target["summary_prompt_version"] = json!(prompt);
        changed.output_capacity_bytes = capacity;
        assert_eq!(
            changed.validate_identity(&config.llm).unwrap_err().code,
            "MODEL_PLAN_INVALID"
        );
    }
    assert_eq!(
        digest(&plan.bytes().unwrap()),
        "00999321a0c363665881c2777a1082aeacba0d16bfd7a3857d6fefbef3b17990"
    );
    assert_eq!(
        digest(input.template.as_bytes()),
        "86b4ea72e1aedcc1e2d15b2422a27ccfd87c4642e50308ec692f8554cf569ec8"
    );
    let output = PersonalOutput {
        items: serde_json::from_value(model_mock::reply(&plan.request)["items"].take()).unwrap(),
        omitted: 0,
        compaction_error: None,
    };
    let mut report = input.report(&config.report.root_alias, Some(Ok(output)));
    let body = input.render_output(&mut report).unwrap();
    let attachment = report.evidence_attachment.unwrap();
    assert_eq!(
        digest(attachment.markdown.as_bytes()),
        "4a86cdb7058d7e383943351e3ff6766be226128e343218463915257dab14b241"
    );
    assert_eq!(
        digest(body.as_bytes()),
        "96eacbf79cd8da1f16db5ecf2799c967fdad5febb402322e2cd5cd4f07f3494e"
    );
}

struct Offline;

impl ModelTransport for Offline {
    fn prepare(&self) -> Result<(), ai_daily_report::ReportError> {
        panic!("历史回放必须使用已审计的响应")
    }

    fn send(&self, _: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
        unreachable!()
    }
}

#[test]
#[ignore = "需要 AI_DAILY_TEST_REPLAY_FIXTURES 指向旧包合成验收目录"]
fn three_historical_inputs_replay_identical_summary_and_attachment_bytes() {
    let fixture_root = PathBuf::from(std::env::var_os("AI_DAILY_TEST_REPLAY_FIXTURES").unwrap());
    let manifest: Value =
        serde_json::from_slice(&fs::read(fixture_root.join("verification.json")).unwrap()).unwrap();
    assert_eq!(manifest["remote_model_requests"], 0);
    let cases = manifest["saved_replay"].as_array().unwrap();
    // 不能只相信清单自报的版本。重复一份 v6 样本会让 v5 解码器完全没有被执行。
    let required = [
        ("rich/facts-base", 5, 6),
        ("rich/facts-final", 6, 7),
        ("once/facts-final", 6, 7),
    ];
    assert_eq!(cases.len(), required.len());
    // 原验收目录只有三份材料。补充的旧版 v7 必须仍采用冻结上限引入前的规则。
    let legacy_v7 = manifest
        .get("historical_v7")
        .map(|golden| (golden, ("v7/facts-1500", 7, 8)));
    let mut inputs = BTreeSet::new();
    for (golden, (fixture, version, plan_version)) in cases.iter().zip(required).chain(legacy_v7) {
        let fixture = fixture_root.join("history-inputs").join(fixture);
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let settings: Value =
            serde_json::from_slice(&fs::read(fixture.join("config/settings.yaml")).unwrap())
                .unwrap();
        assert!(settings["llm"]["base_url"]
            .as_str()
            .unwrap()
            .starts_with("http://127.0.0.1:"));
        let config = replay_config(root, &settings["llm"]);
        let database = root.join("isolated.sqlite3");
        fs::copy(fixture.join("db/reports.sqlite3"), &database).unwrap();
        let now = Utc::now();
        let store = Store::open(&database, now).unwrap();
        let run = store.current("2026-11-10").unwrap().unwrap();
        let id = &run.run_id;
        let audits = store.calls(id).unwrap();
        let call = &audits[0];
        assert_eq!(call["response_sha256"], golden["response_sha256"]);
        let snapshot_ref = SnapshotRef {
            path: run.snapshot_path.clone().unwrap(),
            sha256: run.snapshot_sha256.clone().unwrap(),
        };
        assert_eq!(snapshot_ref.sha256, golden["input_sha256"]);
        assert!(inputs.insert(snapshot_ref.sha256.clone()), "重复的输入快照");
        let source =
            ai_daily_report::processing_cache::snapshots_dir(&fixture.join("data")).join(id);
        let snapshots = SnapshotStore::new(root.join("snapshots"), 16 * 1024 * 1024).unwrap();
        let isolated_run = snapshots.root.join(id);
        fs::create_dir(&isolated_run).unwrap();
        for entry in fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            assert!(entry.file_type().unwrap().is_file());
            fs::copy(entry.path(), isolated_run.join(entry.file_name())).unwrap();
        }
        let frozen = snapshots.read(&snapshot_ref).unwrap();
        if version == 7 {
            assert!(frozen["prompts"].get("body_max_chars").is_none());
            assert_eq!(frozen["plan"]["target"]["publication"]["max_chars"], 1_500);
        }
        let input: PersonalInput = serde_json::from_value(frozen).unwrap();
        let plan = input.plan.as_ref().unwrap();
        assert_eq!((input.version, plan.version), (version, plan_version));
        assert_eq!(input.version, golden["version"]);
        assert_eq!(digest(&plan.bytes().unwrap()), call["request_sha256"]);
        if let Some(expected) = golden.get("request_sha256") {
            assert_eq!(&call["request_sha256"], expected);
        }
        let started = Instant::now();
        let runner = ModelRunner {
            store: &store,
            snapshots: &snapshots,
            transport: &Offline,
            llm: &config.llm,
            allow_new_calls: false,
            run_id: id,
            started_at: now,
            started,
            deadline: started + Duration::from_secs(30),
        };
        let generated = generate(&runner, plan).unwrap();
        let mut report = input.report(&config.report.root_alias, Some(Ok(generated)));
        let markdown = input.render_output(&mut report).unwrap();
        let attachment = report.evidence_attachment.unwrap();
        assert_eq!(
            digest(markdown.as_bytes()),
            golden["body_sha256"],
            "{}",
            golden["case"]
        );
        assert_eq!(
            attachment.sha256, golden["attachment_sha256"],
            "{}",
            golden["case"]
        );
        let original = fixture.join("reports/2026-11");
        assert_eq!(
            markdown.as_bytes(),
            fs::read(original.join("2026-11-10.md")).unwrap()
        );
        assert_eq!(
            attachment.markdown.as_bytes(),
            fs::read(original.join(attachment.link("2026-11-10"))).unwrap()
        );
        assert_eq!(store.calls(id).unwrap(), audits);
    }
}
