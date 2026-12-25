use crate::{types::MAX_HTTP_RESPONSE_BYTES, ReportError};
use reqwest::blocking::Client;
use serde::Deserialize;
use std::{io::Read, time::Duration};

#[derive(Deserialize)]
struct Catalog {
    data: Vec<Model>,
}

#[derive(Deserialize)]
struct Model {
    id: String,
    #[serde(default)]
    native_endpoints: Vec<String>,
}

pub(super) fn check(client: &Client, model: &str) -> Result<(), ReportError> {
    probe(client, "http://127.0.0.1:3425/v1/models", model)
}

fn probe(client: &Client, url: &str, model: &str) -> Result<(), ReportError> {
    let unavailable = || {
        ReportError::new(
            "MAGPIE_UNAVAILABLE",
            "本机 Magpie 不可用，请检查服务是否已启动",
        )
    };
    let invalid = || ReportError::new("MAGPIE_CATALOG_INVALID", "Magpie 返回的模型列表无效或过大");
    let response = client
        .get(url)
        .timeout(Duration::from_secs(5))
        .send()
        .map_err(|_| unavailable())?;
    if !response.status().is_success() {
        return Err(unavailable());
    }
    // 仅查询可用模型，不含凭据和工作材料。不要在日志中记录服务端响应正文。
    let mut bytes = Vec::new();
    response
        .take(MAX_HTTP_RESPONSE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unavailable())?;
    if bytes.len() > MAX_HTTP_RESPONSE_BYTES {
        return Err(invalid());
    }
    let catalog: Catalog = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    // 目录标注的是上游原生接口。Magpie 将本机的 Chat 请求和响应双向转换为 Codex Responses。
    let native = if model.starts_with("codex/") {
        "/v1/responses"
    } else {
        "/v1/chat/completions"
    };
    if !catalog.data.iter().any(|entry| {
        entry.id == model
            && entry
                .native_endpoints
                .iter()
                .any(|endpoint| endpoint == native)
    }) {
        return Err(ReportError::new(
            "MAGPIE_MODEL_UNAVAILABLE",
            "Magpie 中没有指定模型或原生接口不匹配",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    fn catalog(status: u16, body: String) -> Result<(), ReportError> {
        catalog_for("bochu/deepseek-flash", status, body)
    }

    fn catalog_for(model: &str, status: u16, body: String) -> Result<(), ReportError> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/models", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut lines = BufReader::new(&socket).lines();
            assert_eq!(lines.next().unwrap().unwrap(), "GET /v1/models HTTP/1.1");
            for line in lines {
                let line = line.unwrap();
                if line.is_empty() {
                    break;
                }
                assert!(!line.to_lowercase().starts_with("authorization:"));
            }
            write!(
                socket,
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let result = probe(&client, &url, model);
        server.join().unwrap();
        result
    }

    #[test]
    fn magpie_codex_requires_exact_responses_model_for_chat_translation() {
        let model = "codex/gpt-6.2-sol";
        let supported =
            r#"{"data":[{"id":"codex/gpt-6.2-sol","native_endpoints":["/v1/responses"]}]}"#;
        catalog_for(model, 200, supported.into()).unwrap();
        for data in [
            supported.replace("6.2-sol", "6.3-astra"),
            supported.replace("responses", "messages"),
            supported.replace("responses", "chat/completions"),
        ] {
            assert_eq!(
                catalog_for(model, 200, data).unwrap_err().code,
                "MAGPIE_MODEL_UNAVAILABLE"
            );
        }
    }

    #[test]
    fn magpie_requires_an_exact_chat_model_and_a_bounded_valid_catalog() {
        let supported = r#"{"data":[{"id":"bochu/deepseek-flash","native_endpoints":["/v1/chat/completions"]}]}"#;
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
}
