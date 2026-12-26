#[path = "support/command.rs"]
mod command;
#[path = "support/worker_path.rs"]
mod worker_path;
use ai_daily_report::{
    config::AppConfig,
    health,
    model::transport::{HttpResponse, HttpTransport, ModelTransport, TransportFailure},
    operations,
    run::App,
};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-10-15T03:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}
fn fixture() -> (tempfile::TempDir, AppConfig) {
    let dir = tempfile::Builder::new()
        .prefix("rust report & 中文 ")
        .tempdir()
        .unwrap();
    fs::create_dir(dir.path().join("config")).unwrap();
    fs::create_dir(dir.path().join("work")).unwrap();
    fs::write(dir.path().join("config/settings.yaml"),"paths:\n  work_dir: work\nllm:\n  max_request_utf8_bytes: 64000\n  context_window_tokens: 100000\n  verified_max_output_tokens: 8192\n").unwrap();
    fs::write(dir.path().join("ai-daily-report.exe"), b"task-plan-fixture").unwrap();
    let mut config = AppConfig::load_with_env(
        dir.path(),
        None,
        &BTreeMap::from([("DEEPSEEK_API_KEY".into(), "synthetic-key".into())]),
    )
    .unwrap();
    config.pdf_worker_path = worker_path::pdf_worker();
    fs::create_dir(dir.path().join("templates")).unwrap();
    for (name, body) in operations::TEMPLATES {
        fs::write(dir.path().join("templates").join(name), body).unwrap();
    }
    (dir, config)
}
struct Network(bool);

#[test]
fn invalid_magpie_route_after_loading_is_rejected_before_network_access() {
    let (_dir, mut config) = fixture();
    config.llm.local_magpie = true;
    let app = App::open(config, now()).unwrap();
    assert_eq!(
        operations::doctor(&app, false, now()).unwrap_err().code,
        "CONFIG_INVALID"
    );
    assert_eq!(
        app.transport.prepare().unwrap_err().code,
        "MODEL_TRANSPORT_INVALID"
    );
    assert!(matches!(
        app.transport.send(b"{}", Duration::ZERO),
        Err(TransportFailure::Configuration)
    ));
}

#[test]
fn gateway_authentication_precedes_proxy_setup_and_preserves_offline_diagnostics() {
    let (dir, _) = fixture();
    let mut config = AppConfig::load_with_env(dir.path(), None, &BTreeMap::new()).unwrap();
    config.pdf_worker_path = worker_path::pdf_worker();
    config.proxy_http = "http://[".into();
    let app = App::open(config, now()).unwrap();
    let diagnostic = operations::doctor(&app, false, now()).unwrap_err();
    assert_eq!(diagnostic.code, "MODEL_CREDENTIAL_MISSING");
    assert_eq!(diagnostic.message, "模型凭据尚未配置");
    let send = app.transport.prepare().unwrap_err();
    assert_eq!(send.code, diagnostic.code);
    assert_eq!(send.message, "缺少模型服务凭据");
}

#[test]
fn gateway_authorizes_only_the_post_and_bounds_response_bytes() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    const MAX_HTTP_RESPONSE_BYTES: usize = 1_048_576;

    let (_dir, mut config) = fixture();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    config.llm.base_url = format!("http://{}/v1/", listener.local_addr().unwrap());
    let transport = HttpTransport::new(&config);
    transport.prepare().unwrap();
    let server = std::thread::spawn(move || {
        for extra in 0..=1 {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&socket);
            let mut headers = Vec::new();
            for line in reader.by_ref().lines() {
                let line = line.unwrap();
                if line.is_empty() {
                    break;
                }
                headers.push(line);
            }
            assert_eq!(headers[0], "POST /v1/chat/completions HTTP/1.1");
            assert!(headers
                .iter()
                .any(|line| line.eq_ignore_ascii_case("Authorization: Bearer synthetic-key")));
            let mut request = [0; 2];
            reader.read_exact(&mut request).unwrap();
            assert_eq!(&request, b"{}");
            let size = MAX_HTTP_RESPONSE_BYTES + extra;
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            socket.write_all(&vec![b'x'; size]).unwrap();
        }
    });
    let send = || transport.send(b"{}", Duration::from_secs(10));
    assert_eq!(send().unwrap().body.len(), MAX_HTTP_RESPONSE_BYTES);
    assert!(matches!(send(), Err(TransportFailure::InvalidResponse)));
    server.join().unwrap();
}

#[test]
fn magpie_equivalent_urls_cannot_be_loaded_as_authenticated_gateways() {
    let (dir, _) = fixture();
    for url in [
        "http://127.0.0.1:3425/v1",
        "HTTP://127.0.0.1:3425/v1",
        "http://127.1:3425/v1",
        "http://127.0.0.1:03425/old/../v1",
        "http://127.0.0.1:3425/v1/.",
        "http://127.0.0.1:3425/v1/old/..",
        "http://127.0.0.1:3425/v1/%2e",
    ] {
        for (provider, model) in [
            ("openai", "codex/gpt-6.2-sol"),
            ("deepseek", "bochu/deepseek-flash"),
            ("openai", "bochu/deepseek-flash"),
            ("deepseek", "codex/"),
        ] {
            let env = BTreeMap::from([
                ("DAILY_REPORT_LLM__PROVIDER".into(), provider.into()),
                ("DAILY_REPORT_LLM__MODEL_ID".into(), model.into()),
                ("DAILY_REPORT_LLM__BASE_URL".into(), url.into()),
                ("OPENAI_API_KEY".into(), "synthetic-upstream-key".into()),
                ("DEEPSEEK_API_KEY".into(), "synthetic-company-key".into()),
            ]);
            let result = AppConfig::load_with_env(dir.path(), None, &env);
            let error = result
                .err()
                .unwrap_or_else(|| panic!("accepted {model} at {url}"));
            assert_eq!(error.code, "CONFIG_INVALID");
            assert!(error.message.contains("llm.local_magpie"));
        }
    }
}

#[test]
fn magpie_route_checks_preserve_explicit_gateway_and_legacy_openai_access() {
    let (dir, _) = fixture();
    let mut env = BTreeMap::from([
        ("DAILY_REPORT_LLM__PROVIDER".into(), "openai".into()),
        (
            "DAILY_REPORT_LLM__MODEL_ID".into(),
            "openai/gpt-6.1-terra".into(),
        ),
        (
            "DAILY_REPORT_LLM__BASE_URL".into(),
            "http://127.0.0.1:3425/v1".into(),
        ),
        ("OPENAI_API_KEY".into(), "synthetic-gateway-key".into()),
    ]);
    let load = |vars: &BTreeMap<String, String>| AppConfig::load_with_env(dir.path(), None, vars);
    let mut legacy = load(&env).unwrap();
    assert_eq!(legacy.api_key(), "synthetic-gateway-key");
    assert!(!legacy.llm.local_magpie);
    legacy.llm.model_id = "codex/gpt-6.2-sol".into();
    legacy.llm.base_url = "HTTP://127.1:3425/v1/old/..".into();
    let app = App::open(legacy, now()).unwrap();
    assert_eq!(
        app.transport.prepare().unwrap_err().code,
        "MODEL_TRANSPORT_INVALID"
    );
    env.insert(
        "DAILY_REPORT_LLM__MODEL_ID".into(),
        "codex/gpt-6.2-sol".into(),
    );
    env.insert(
        "DAILY_REPORT_LLM__BASE_URL".into(),
        "https://gateway.example.org/v1".into(),
    );
    assert_eq!(load(&env).unwrap().api_key(), "synthetic-gateway-key");
    env.insert("DAILY_REPORT_LLM__LOCAL_MAGPIE".into(), "true".into());
    env.insert(
        "DAILY_REPORT_LLM__BASE_URL".into(),
        "HTTP://127.1:3425/v1".into(),
    );
    assert_eq!(load(&env).unwrap_err().code, "CONFIG_INVALID");
}

#[test]
fn magpie_is_opt_in_local_only_and_never_inherits_provider_credentials() {
    let (dir, original) = fixture();
    let env = BTreeMap::from([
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
        ("DEEPSEEK_API_KEY".into(), "synthetic-company-key".into()),
    ]);
    let load = |vars: &BTreeMap<String, String>| AppConfig::load_with_env(dir.path(), None, vars);
    let mut config = load(&env).unwrap();
    config.pdf_worker_path = worker_path::pdf_worker();
    assert!(config.api_key().is_empty());
    config.llm.max_tokens = 393_216;
    config.llm.verified_max_output_tokens = Some(393_216);
    config.llm.context_window_tokens = Some(1_000_000);
    config.llm.max_request_utf8_bytes = 1_600_000;
    assert_eq!(
        ai_daily_report::model::plan::request_limit(&config.llm, 393_216).unwrap(),
        605_760
    );
    let plan = operations::task_plan_kind(&config, "S-1-5-21-123", now(), "daily").unwrap();
    assert_eq!(plan["llm"]["local_magpie"], true);
    assert_eq!(plan["credential_present"], false);
    assert_eq!(plan["model_check_verified"], false);
    assert!(!plan.to_string().contains("synthetic-company-key"));
    let app = App::open(config, now()).unwrap();
    assert_eq!(
        operations::doctor(&app, false, now()).unwrap()["model"]["calls"],
        0
    );
    let mut regular = env.clone();
    regular.remove("DAILY_REPORT_LLM__LOCAL_MAGPIE");
    assert!(load(&regular).is_err());
    regular.insert(
        "DAILY_REPORT_LLM__BASE_URL".into(),
        "https://gateway.example.org/v1".into(),
    );
    let regular = load(&regular).unwrap();
    assert_eq!(regular.api_key(), "synthetic-company-key");
    assert_ne!(
        regular.fingerprint(false).unwrap(),
        app.config.fingerprint(false).unwrap()
    );
    assert!(!original.api_key().is_empty());
    for (field, value) in [
        ("BASE_URL", "http://127.0.0.1:3425.example.org/v1"),
        ("BASE_URL", "https://example.org/v1"),
        ("BASE_URL", "http://127.0.0.1:3425/v1?test"),
        ("PROVIDER", "openai"),
        ("MODEL_ID", "other/deepseek-flash"),
    ] {
        let key = format!("DAILY_REPORT_LLM__{field}");
        let mut changed = env.clone();
        changed.insert(key, value.into());
        assert!(load(&changed).is_err());
    }
}

impl ModelTransport for Network {
    fn send(&self, request: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
        if !self.0 {
            return Ok(HttpResponse {
                status: 400,
                body: b"{}".to_vec(),
            });
        }
        let value: Value = serde_json::from_slice(request).unwrap();
        assert!(value["messages"][0]["content"]
            .as_str()
            .unwrap()
            .starts_with(ai_daily_report::model::personal::SCAN_PROMPT_V9));
        let input: Value =
            serde_json::from_str(value["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(input["max_chars"], 20_000);
        assert_eq!(input["sources"][0]["source_id"], "user_input");
        assert!(input["sources"][0]["text"]
            .as_str()
            .unwrap()
            .contains("虚构"));
        let content = json!({"schema_version":5,"items":[{"title":"接口检查","text":"采购审批方案待评审。","kind":"attention","statement_kind":"user_statement","source_ids":["user_input"]}]});
        Ok(HttpResponse{status:200,body:json!({"choices":[{"finish_reason":"stop","message":{"content":content.to_string()}}],"usage":{"total_tokens":123}}).to_string().into_bytes()})
    }
}
struct OpenAiNetwork(Option<&'static str>);
impl ModelTransport for OpenAiNetwork {
    fn send(&self, request: &[u8], timeout: Duration) -> Result<HttpResponse, TransportFailure> {
        let value: Value = serde_json::from_slice(request).unwrap();
        if let Some(effort) = self.0 {
            assert_eq!(value["reasoning_effort"], effort);
            assert!(value["max_completion_tokens"].as_u64().unwrap() > 0);
            assert!(value.get("max_tokens").is_none());
            assert_eq!(value.get("temperature").is_some(), effort == "none");
        } else {
            assert!(value["max_tokens"].as_u64().unwrap() > 0);
            assert!(value.get("max_completion_tokens").is_none());
            assert!(value.get("reasoning_effort").is_none());
            assert!(value.get("temperature").is_some());
        }
        assert!(value.get("thinking").is_none());
        assert!(value.get("extra_body").is_none());
        Network(true).send(request, timeout)
    }
}

#[test]
fn magpie_codex_uses_audited_chat_without_upstream_keys_or_remote_routes() {
    let (dir, _) = fixture();
    let env = BTreeMap::from([
        ("DAILY_REPORT_LLM__LOCAL_MAGPIE".into(), "true".into()),
        ("DAILY_REPORT_LLM__PROVIDER".into(), "openai".into()),
        (
            "DAILY_REPORT_LLM__MODEL_ID".into(),
            "codex/gpt-6.2-sol".into(),
        ),
        (
            "DAILY_REPORT_LLM__BASE_URL".into(),
            "http://127.0.0.1:3425/v1".into(),
        ),
        ("DAILY_REPORT_LLM__REASONING_EFFORT".into(), "low".into()),
        ("OPENAI_API_KEY".into(), "synthetic-upstream-key".into()),
    ]);
    let load = |vars: &BTreeMap<String, String>| AppConfig::load_with_env(dir.path(), None, vars);
    let mut config = load(&env).unwrap();
    config.pdf_worker_path = worker_path::pdf_worker();
    assert!(config.api_key().is_empty());
    let mut app = App::open(config, now()).unwrap();
    app.transport = Box::new(OpenAiNetwork(Some("low")));
    assert_eq!(operations::model_check(&app, now()).unwrap()["calls"], 1);
    let plan = operations::task_plan_kind(&app.config, "S-1-5-21-123", now(), "daily").unwrap();
    assert_eq!(plan["model_check_verified"], true);
    assert_eq!(plan["credential_present"], false);
    assert_eq!(
        plan["endpoint"],
        "http://127.0.0.1:3425/v1/chat/completions"
    );
    assert!(!plan.to_string().contains("synthetic-upstream-key"));
    for (key, value) in [
        ("LOCAL_MAGPIE", "false"),
        ("PROVIDER", "deepseek"),
        ("BASE_URL", "https://example.org/v1"),
        ("MODEL_ID", "codex/"),
        ("MODEL_ID", "codex/../other"),
        ("MODEL_ID", "openai/gpt-6.2-sol"),
    ] {
        let mut changed = env.clone();
        changed.insert(format!("DAILY_REPORT_LLM__{key}"), value.into());
        assert!(load(&changed).is_err(), "{key}={value}");
    }
}

#[test]
fn openai_model_probe_audits_modern_and_legacy_request_formats() {
    for effort in [None, Some("none"), Some("medium")] {
        let (_dir, mut config) = fixture();
        config.llm.provider = "openai".into();
        config.llm.model_id = "gpt-6-luna".into();
        config.llm.reasoning_effort = effort.map(str::to_owned);
        config.validate().unwrap();
        let mut app = App::open(config, now()).unwrap();
        app.transport = Box::new(OpenAiNetwork(effort));
        let result = operations::model_check(&app, now()).unwrap();
        assert_eq!(result["calls"], 1);
        let calls = app.store.calls(result["run_id"].as_str().unwrap()).unwrap();
        assert_eq!(calls[0]["status"], "succeeded");
        assert_eq!(
            operations::task_plan_kind(&app.config, "S-1-5-21-123", now(), "daily").unwrap()
                ["model_check_verified"],
            true
        );
    }
}

#[test]
fn reasoning_configuration_preserves_legacy_fingerprints_and_rejects_mixed_protocols() {
    let (_dir, mut config) = fixture();
    let fingerprint = config.fingerprint(false).unwrap();
    let mut serialized = serde_json::to_value(&config.llm).unwrap();
    assert!(serialized.get("reasoning_effort").is_none());
    serialized["reasoning_effort"] = Value::Null;
    config.llm = serde_json::from_value(serialized).unwrap();
    assert_eq!(config.fingerprint(false).unwrap(), fingerprint);
    config.llm.reasoning_effort = Some("none".into());
    assert_eq!(config.validate().unwrap_err().code, "CONFIG_INVALID");
    config.llm.provider = "openai".into();
    config.validate().unwrap();
    config.llm.thinking_mode = Some("disabled".into());
    assert_eq!(config.validate().unwrap_err().code, "CONFIG_INVALID");
    config.llm.thinking_mode = None;
    config.llm.reasoning_effort = Some("unsupported".into());
    assert_eq!(config.validate().unwrap_err().code, "CONFIG_INVALID");
}

#[test]
fn model_limits_have_the_same_readiness_in_config_task_and_request_planning() {
    let (_dir, mut config) = fixture();
    for (context, maximum, missing) in [
        (None, None, Some("模型上下文容量尚未确认")),
        (None, Some(256), Some("模型上下文容量尚未确认")),
        (Some(4096), None, Some("模型输出容量尚未确认")),
        (Some(4096), Some(256), None),
    ] {
        config.llm.context_window_tokens = context;
        config.llm.verified_max_output_tokens = maximum;
        assert_eq!(
            config.config_check()["model_limits_verified"],
            missing.is_none()
        );
        let plan = operations::task_plan(&config, "S-1-5-21-123", now()).unwrap();
        assert_eq!(plan["capabilities_configured"], missing.is_none());

        let limit = ai_daily_report::model::plan::request_limit(&config.llm, 128);
        if let Some(message) = missing {
            let error = limit.unwrap_err();
            assert_eq!(error.code, "MODEL_CAPABILITY_UNVERIFIED");
            assert_eq!(error.message, message);
        } else {
            assert_eq!(limit.unwrap(), 4096 - 1024 - 128);
        }
    }
}

#[test]
fn task_plan_reports_effective_storage_without_changing_identity_or_xml() {
    let (_dir, config) = fixture();
    let mut moved = config.clone();
    let root = &config.paths.data_dir;
    moved.paths.db_dir = root.join("other-db");
    moved.paths.reports_dir = root.join("other-reports");
    moved.paths.log_dir = root.join("other-logs");
    moved.index_db_path = root.join("separate-index/scan_cache_v4.sqlite3");
    for kind in ["daily", "health"] {
        let plan = |cfg| operations::task_plan_kind(cfg, "S-1-5-21-123", now(), kind).unwrap();
        let mut expected = plan(&config);
        let actual = plan(&moved);
        for (field, path) in [
            ("db_dir", &moved.paths.db_dir),
            ("reports_dir", &moved.paths.reports_dir),
            ("log_dir", &moved.paths.log_dir),
            ("index_db_path", &moved.index_db_path),
        ] {
            expected[field] = json!(ai_daily_report::infra::fs::display_path(path));
            assert!(!path.exists());
        }
        assert_eq!(actual, expected);
    }
}

#[test]
fn task_plan_is_read_only_escapes_xml_and_uses_direct_rust_entry() {
    let (_dir, config) = fixture();
    let plan = operations::task_plan(&config, "S-1-5-21-123", now()).unwrap();
    assert!(!config.paths.db_dir.exists());
    assert_eq!(plan["model_check_verified"], false);
    assert!(plan["xml"].as_str().unwrap().contains("&amp;"));
    assert!(plan["xml"].as_str().unwrap().contains("09:00:00+08:00"));
    assert!(plan["arguments"]
        .as_str()
        .unwrap()
        .ends_with("daily --scheduled"));
    assert!(plan["program"]
        .as_str()
        .unwrap()
        .ends_with("ai-daily-report.exe"));
    assert!(!plan.to_string().contains("synthetic-key"));
    assert!(operations::task_plan(&config, "S-1-<script>", now()).is_err());
}
#[test]
fn strict_doctor_uses_real_same_build_workers_and_checks_packaged_templates() {
    let (dir, config) = fixture();
    let app = App::open(config, now()).unwrap();
    let templates = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
    let names = fs::read_dir(&templates)
        .unwrap()
        .map(|file| file.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("daily_") && name.ends_with(".md"))
        .collect::<BTreeSet<_>>();
    assert_eq!(
        names,
        operations::TEMPLATES
            .iter()
            .map(|(name, _)| (*name).to_owned())
            .collect()
    );
    for (name, body) in operations::TEMPLATES {
        assert_eq!(
            fs::read(templates.join(name)).unwrap(),
            body.as_bytes(),
            "{name}"
        );
    }
    let value = operations::doctor(&app, false, now()).unwrap();
    assert_eq!(value["status"], "ok");
    assert_eq!(value["templates"], names.len());
    assert_eq!(value["build"], env!("AI_DAILY_REPORT_BUILD"));
    assert_eq!(
        value["parser_content_identity"],
        daily_parsers::PARSER_CONTENT_IDENTITY
    );
    assert_eq!(value["model"]["calls"], 0);
    let scanner = value["scanner"].as_object().unwrap();
    assert_eq!(
        scanner.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        BTreeSet::from(["checks", "status"])
    );
    assert_eq!(scanner["status"], "ok");
    let checks = scanner["checks"].as_array().unwrap();
    assert_eq!(
        checks
            .iter()
            .map(|check| check["name"].as_str().unwrap())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["scan_cache_v4", "office_parser", "pdf_worker"])
    );
    assert!(checks
        .iter()
        .all(|check| check["status"] == "ok" && !check["message"].as_str().unwrap().is_empty()));
    assert_eq!(app.store.list_runs(None, 100).unwrap().len(), 0);
    for name in [
        "daily_prompt.md",
        "daily_compact_prompt.md",
        "daily_render_template.md",
    ] {
        let path = dir.path().join("templates").join(name);
        fs::write(&path, "changed").unwrap();
        assert_eq!(
            operations::doctor(&app, false, now()).unwrap_err().code,
            "TEMPLATE_BUILD_MISMATCH"
        );
        fs::copy(templates.join(name), &path).unwrap();
    }
}
#[test]
fn model_probe_does_not_retry_invalid_responses() {
    struct InvalidResponse;
    impl ModelTransport for InvalidResponse {
        fn send(&self, _: &[u8], _: Duration) -> Result<HttpResponse, TransportFailure> {
            Ok(HttpResponse {
                status: 200,
                body: b"{}".to_vec(),
            })
        }
    }
    let (_dir, mut config) = fixture();
    config.llm.invalid_response_retries = 1;
    config.llm.max_retries = 3;
    let mut app = App::open(config, now()).unwrap();
    app.transport = Box::new(InvalidResponse);
    assert_eq!(
        operations::model_check(&app, now()).unwrap_err().code,
        "MODEL_RESPONSE_INVALID"
    );
    let runs = app.store.list_runs(None, 10).unwrap();
    let run_id = runs[0]["run_id"].as_str().unwrap();
    assert_eq!(app.store.calls(run_id).unwrap().len(), 1);
    assert_eq!(app.config.llm.invalid_response_retries, 1);
}

#[test]
fn explicit_model_probe_is_audited_and_task_plan_requires_current_config_success() {
    let (_dir, config) = fixture();
    let mut app = App::open(config, now()).unwrap();
    app.transport = Box::new(Network(true));
    let result = operations::model_check(&app, now()).unwrap();
    assert_eq!(result["calls"], 1);
    let record = app.store.get(result["run_id"].as_str().unwrap()).unwrap();
    let snapshot: Value = serde_json::from_slice(
        &fs::read(
            app.processing
                .as_ref()
                .unwrap()
                .snapshots_dir()
                .join(record.snapshot_path.unwrap()),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(snapshot["plan"]["version"], 8);
    assert_eq!(snapshot["plan"]["target"]["summary_prompt_version"], 9);
    assert_eq!(
        snapshot["plan"]["target"]["publication"]["max_chars"],
        20_000
    );
    let calls = app.store.calls(result["run_id"].as_str().unwrap()).unwrap();
    assert_eq!(calls[0]["status"], "succeeded");
    assert_eq!(
        calls[0]["request_sha256"],
        ai_daily_report::snapshots::digest(
            &ai_daily_report::snapshots::canonical_json(&snapshot["plan"]["request"]).unwrap()
        )
    );
    assert_eq!(
        operations::task_plan(&app.config, "S-1-5-21-123", now()).unwrap()["model_check_verified"],
        true
    );
    app.config.llm.temperature = 0.1;
    assert_eq!(
        operations::task_plan(&app.config, "S-1-5-21-123", now()).unwrap()["model_check_verified"],
        false
    );
    app.transport = Box::new(Network(false));
    assert_eq!(
        operations::model_check(&app, now()).unwrap_err().code,
        "MODEL_HTTP_ERROR"
    );
    assert_eq!(app.store.list_runs(None, 100).unwrap().len(), 2);
}

#[test]
fn model_check_survives_pressure_and_expiry_without_keeping_diagnostic_rows() {
    for pressure in [false, true] {
        let (_dir, config) = fixture();
        let mut app = App::open(config, now()).unwrap();
        app.transport = Box::new(Network(true));
        let probe = operations::model_check(&app, now()).unwrap();
        let id = probe["run_id"].as_str().unwrap();
        let later = if pressure {
            // 模拟大文件的来源明细挤占 8 MiB 诊断预算，未达到时间阈值。
            let conn = app.store.connection().unwrap();
            // 旧包没有独立的验证记录，升级后首次压缩也要保留原成功状态。
            conn.execute(
                "DELETE FROM report_metadata WHERE key GLOB 'model_check_success_v1:*'",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO report_run_sources VALUES(?,'big',json_object('text',printf('%*s',8388608,'')))",
                [id],
            ).unwrap();
            now()
        } else {
            now() + chrono::Duration::days(31)
        };
        let root = app.processing.as_ref().unwrap().snapshots_dir();
        app.store.compact_personal(later, &root).unwrap();
        app.store.compact_personal(later, &root).unwrap();
        assert!(app.store.list_runs(None, 100).unwrap().is_empty());
        assert!(app.store.calls(id).unwrap().is_empty());
        let mut config = app.config.clone();
        drop(app);
        let verified = |cfg: &AppConfig| {
            operations::task_plan_kind(cfg, "S-1-5-21-123", later, "daily").unwrap()
                ["model_check_verified"]
                == true
        };
        assert!(verified(&config), "pressure={pressure}");
        config.llm.model_id.push_str("-other");
        assert!(!verified(&config));
    }
}

#[test]
fn model_check_receipt_is_atomic_and_repeated_probes_share_one_key() {
    let (_dir, config) = fixture();
    let mut app = App::open(config, now()).unwrap();
    app.transport = Box::new(Network(true));
    let conn = app.store.connection().unwrap();
    conn.execute_batch(
        "CREATE TRIGGER reject_receipt BEFORE INSERT ON report_metadata
         WHEN NEW.key GLOB 'model_check_success_v1:*'
         BEGIN SELECT RAISE(ABORT,'simulated write failure'); END;",
    )
    .unwrap();
    assert!(operations::model_check(&app, now()).is_err());
    assert_eq!(
        operations::task_plan(&app.config, "S-1-5-21-123", now()).unwrap()["model_check_verified"],
        false
    );
    conn.execute_batch("DROP TRIGGER reject_receipt").unwrap();
    operations::model_check(&app, now()).unwrap();
    let latest = operations::model_check(&app, now()).unwrap();
    let receipt = || {
        conn.query_row(
            "SELECT value FROM report_metadata WHERE key=?",
            [format!(
                "model_check_success_v1:{}",
                app.config.fingerprint(false).unwrap()
            )],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
    };
    assert_eq!(receipt(), latest["run_id"]);
    app.store
        .compact_personal(
            now() + chrono::Duration::days(31),
            &app.processing.as_ref().unwrap().snapshots_dir(),
        )
        .unwrap();
    assert_eq!(receipt(), latest["run_id"]);
}

#[test]
#[ignore = "requires the retained phase-three Windows bundle"]
fn retained_scanner_archive_includes_wal_and_preserves_original() {
    let old = PathBuf::from(std::env::var_os("AI_DAILY_RETAINED_BUNDLE").unwrap());
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("scanner.sqlite3");
    let conn = rusqlite::Connection::open(&source).unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL;CREATE TABLE sample(value TEXT);INSERT INTO sample VALUES('retained');PRAGMA user_version=3;").unwrap();
    let before = fs::read(&source).unwrap();
    let output = command::isolated(old.join("ai-daily-report.exe"), dir.path())
        .args(["archive-scanner", "--source"])
        .arg(&source)
        .arg("--archive-dir")
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let db = rusqlite::Connection::open_with_flags(
        dir.path().join(result["archive_name"].as_str().unwrap()),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    assert_eq!(fs::read(&source).unwrap(), before);
    assert_eq!(
        db.query_one("SELECT value FROM sample", [], |row| row
            .get::<_, String>(0))
            .unwrap(),
        "retained"
    );
}
#[test]
fn dotenv_uses_fixed_config_parent_and_process_override_without_exposing_values() {
    let (dir, _) = fixture();
    fs::write(
        dir.path().join(".env"),
        "DEEPSEEK_API_KEY='file-key'\nDAILY_REPORT_LLM__MAX_TOKENS=3072\n",
    )
    .unwrap();
    let config = AppConfig::load_with_env(
        dir.path(),
        None,
        &BTreeMap::from([("DEEPSEEK_API_KEY".into(), "process-key".into())]),
    )
    .unwrap();
    assert_eq!(config.api_key(), "process-key");
    assert_eq!(config.llm.max_tokens, 3072);
    assert!(!format!("{config:?}").contains("process-key"));
}

#[test]
fn health_keeps_attention_for_empty_personal_publications() {
    let (_dir, config) = fixture();
    let app = App::open(config, now()).unwrap();
    let db = app.store.connection().unwrap();
    db.execute_batch(
        "INSERT INTO report_runs(run_id,scope_id,target_date,timezone,context_json,config_fingerprint,generation_id,phase,status,created_at,updated_at)
         VALUES ('earlier','personal_work','2026-10-14','Asia/Shanghai','{}','fp','old','generating','failed','2026-10-15T01:00:00+00:00','2026-10-15T01:00:00+00:00'),
                ('current','personal_work','2026-10-14','Asia/Shanghai','{}','fp','new','published','succeeded','2026-10-15T02:00:00+00:00','2026-10-15T02:00:00+00:00');
         INSERT INTO daily_reports(date,completed_work,work_summary,next_plan,raw_json,current_run_id)
         VALUES ('2026-10-14','','','','{}','current');"
    ).unwrap();
    for (version, items, quality, unresolved) in [
        (4, json!([]), "partial", 0),
        (5, json!([]), "partial", 1),
        (6, json!([]), "partial", 1),
        (6, json!([]), "no_changes", 0),
        (6, json!([{"title":"已核对"}]), "partial", 0),
    ] {
        db.execute(
            "UPDATE report_runs SET report_json=?1,quality=?2 WHERE run_id='current'",
            rusqlite::params![
                json!({"schema_version":version,"items":items}).to_string(),
                quality
            ],
        )
        .unwrap();
        let report = health::check(&app.config, "2026-10-14".parse().unwrap(), now()).unwrap();
        let attention = report
            .checks
            .iter()
            .find(|check| check.code == "RUN_ATTENTION")
            .unwrap();
        assert_eq!(attention.evidence["pending"], unresolved);
        assert_eq!(attention.evidence["recent_failures"], unresolved);
    }
}

#[test]
fn scheduled_health_preserves_a_newer_or_already_enriched_observation() {
    let (_dir, config) = fixture();
    let date = now().date_naive();
    let earlier = health::check(&config, date, now()).unwrap();
    let later = health::check(&config, date, now() + chrono::Duration::seconds(1)).unwrap();
    let path = health::persist(&later).unwrap();
    let mut combined = serde_json::to_value(&later).unwrap();
    combined["tasks"] = json!([{"name":"verified"}]);
    let bytes = serde_json::to_vec(&combined).unwrap();
    fs::write(&path, &bytes).unwrap();
    assert_eq!(health::persist(&earlier).unwrap(), path);
    assert_eq!(health::persist(&later).unwrap(), path);
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn strict_doctor_cli_leaves_failed_runs_and_expired_snapshots_untouched() {
    let (dir, config) = fixture();
    let exe_dst = dir.path().join("ai-daily-report.exe");
    fs::copy(env!("CARGO_BIN_EXE_ai-daily-report"), &exe_dst).unwrap();
    let worker_src = worker_path::pdf_worker();
    fs::copy(&worker_src, dir.path().join("ai-daily-pdf-worker.exe")).unwrap();
    let pdfium_src = worker_src.parent().unwrap().join("pdfium.dll");
    fs::copy(&pdfium_src, dir.path().join("pdfium.dll")).unwrap();

    let now = Utc::now();
    let old = now - chrono::Duration::days(40);
    let snapshots_root = ai_daily_report::processing_cache::snapshots_dir(&config.paths.data_dir);
    let app = App::open(config.clone(), old).unwrap();
    let failed_id = ai_daily_report::types::new_run_id();
    let day = (old)
        .with_timezone(&ai_daily_report::types::shanghai())
        .date_naive();
    let context =
        ai_daily_report::types::RunContext::new(failed_id.clone(), old, day, "fp".into()).unwrap();
    app.store
        .create_personal(&context, "report", &failed_id, None, old)
        .unwrap();
    let quota = &app.processing.as_ref().unwrap().quota;
    let store = ai_daily_report::snapshots::SnapshotStore::with_quota(
        snapshots_root.clone(),
        ai_daily_report::processing_cache::MAX_BYTES,
        std::sync::Arc::clone(quota),
    )
    .unwrap();
    let snap = store
        .put_bytes(&failed_id, "personal-input", b"{}")
        .unwrap();
    app.store
        .prepare(&failed_id, &snap, &snap.sha256, &[], old)
        .unwrap();
    app.store
        .fail(&failed_id, "MODEL_QUOTA_EXHAUSTED", false, old)
        .unwrap();
    // Expired (>7d) snapshot tracked in the processing cache ledger.
    let expired_snap = snapshots_root.join("expired-dir/old.json");
    quota.write(&expired_snap, b"expired").unwrap();
    drop(store);
    drop(app);

    let output = command::isolated(&exe_dst, dir.path())
        .env("DEEPSEEK_API_KEY", "synthetic-key")
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .args(["doctor", "--strict"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed["status"], "ok");
    assert_eq!(parsed["model"]["calls"], 0);
    assert!(expired_snap.is_file());
    let conn = rusqlite::Connection::open(config.paths.db_dir.join("reports.sqlite3")).unwrap();
    let count: i64 = conn
        .query_row(
            "SELECT count(*) FROM report_runs WHERE run_id=?",
            [&failed_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
}
