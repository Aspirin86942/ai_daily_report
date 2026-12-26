use super::*;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;

fn catalog(status: u16, body: String) -> Result<(), ReportError> {
    catalog_for("deepseek", "bochu/deepseek-flash", status, body)
}

fn catalog_for(provider: &str, model: &str, status: u16, body: String) -> Result<(), ReportError> {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("config")).unwrap();
    std::fs::write(
        temp.path().join("config/settings.yaml"),
        "paths: {work_dir: work}\n",
    )
    .unwrap();
    let env = BTreeMap::from([
        ("DAILY_REPORT_LLM__LOCAL_MAGPIE".into(), "true".into()),
        ("DAILY_REPORT_LLM__PROVIDER".into(), provider.into()),
        ("DAILY_REPORT_LLM__MODEL_ID".into(), model.into()),
        (
            "DAILY_REPORT_LLM__BASE_URL".into(),
            "http://127.0.0.1:3425/v1///".into(),
        ),
    ]);
    let mut config = AppConfig::load_with_env(temp.path(), None, &env).unwrap();
    config.proxy_http = "http://[".into();
    config.proxy_https = "http://[".into();
    let mut transport = HttpTransport::new(&config);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    // 完成生产路由判定后才替换测试端口，不允许真实请求离开本地替身。
    let Ok(ModelRoute::Magpie { catalog_url, .. }) = &mut transport.route else {
        panic!("expected Magpie route");
    };
    assert_eq!(catalog_url, "http://127.0.0.1:3425/v1/models");
    assert_eq!(
        transport.endpoint,
        "http://127.0.0.1:3425/v1/chat/completions"
    );
    *catalog_url = format!("http://{addr}/v1/models");
    transport.endpoint = format!("http://{addr}/v1/chat/completions");
    listener.set_nonblocking(true).unwrap();
    std::thread::scope(|scope| {
        let client = scope.spawn(|| {
            transport.prepare()?;
            transport.prepare().unwrap();
            let reply = transport.send(b"{}", Duration::from_secs(5)).unwrap();
            assert_eq!(reply.body, b"{}");
            Ok(())
        });
        for (request, response) in [
            ("GET /v1/models HTTP/1.1", body.as_str()),
            ("POST /v1/chat/completions HTTP/1.1", "{}"),
        ] {
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if client.is_finished() {
                            client.join().unwrap()?;
                            panic!("missing request: {request}");
                        }
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Err(e) => panic!("accept: {e}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&socket);
            let mut lines = reader.by_ref().lines();
            assert_eq!(lines.next().unwrap().unwrap(), request);
            for line in lines {
                let line = line.unwrap();
                if line.is_empty() {
                    break;
                }
                assert!(!line.to_lowercase().starts_with("authorization:"));
            }
            if request.starts_with("POST") {
                let mut sent = [0; 2];
                reader.read_exact(&mut sent).unwrap();
                assert_eq!(&sent, b"{}");
            }
            write!(socket, "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).unwrap();
        }
        client.join().unwrap()
    })
}

#[test]
fn magpie_codex_requires_exact_responses_model_for_chat_translation() {
    let model = "codex/gpt-6.2-sol";
    let supported = r#"{"data":[{"id":"codex/gpt-6.2-sol","native_endpoints":["/v1/responses"]}]}"#;
    catalog_for("openai", model, 200, supported.into()).unwrap();
    for data in [
        supported.replace("6.2-sol", "6.3-astra"),
        supported.replace("responses", "messages"),
        supported.replace("responses", "chat/completions"),
    ] {
        assert_eq!(
            catalog_for("openai", model, 200, data).unwrap_err().code,
            "MAGPIE_MODEL_UNAVAILABLE"
        );
    }
}

#[test]
fn magpie_requires_an_exact_chat_model_and_a_bounded_valid_catalog() {
    let supported =
        r#"{"data":[{"id":"bochu/deepseek-flash","native_endpoints":["/v1/chat/completions"]}]}"#;
    catalog(200, supported.into()).unwrap();
    for data in [
        supported.replace("deepseek-flash", "deepseek-v4-flash"),
        supported.replace("chat/completions", "messages"),
    ] {
        assert_eq!(
            catalog(200, data).unwrap_err().code,
            "MAGPIE_MODEL_UNAVAILABLE"
        );
    }
    assert_eq!(
        catalog(503, "offline".into()).unwrap_err().code,
        "MAGPIE_UNAVAILABLE"
    );
    assert_eq!(
        catalog(200, "invalid".into()).unwrap_err().code,
        "MAGPIE_CATALOG_INVALID"
    );
    let padded = format!(
        "{supported}{}",
        " ".repeat(MAX_HTTP_RESPONSE_BYTES + 1 - supported.len())
    );
    assert_eq!(
        catalog(200, padded).unwrap_err().code,
        "MAGPIE_CATALOG_INVALID"
    );
}
