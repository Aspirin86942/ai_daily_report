use crate::{
    config::{valid_endpoint_url, AppConfig},
    types::MAX_HTTP_RESPONSE_BYTES,
    ReportError, MODEL_CONNECTION_FAILED, MODEL_CONNECT_TIMEOUT, MODEL_RESPONSE_INTERRUPTED,
    MODEL_TIMEOUT,
};
use reqwest::{blocking::Client, redirect::Policy, retry};
use std::{io::Read, sync::OnceLock, time::Duration};

mod magpie;

#[derive(Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
pub enum TransportFailure {
    Timeout,
    ConnectTimeout,
    Connection,
    Interrupted,
    InvalidResponse,
    Configuration,
    PermissionDenied,
}

impl TransportFailure {
    pub fn code(self) -> &'static str {
        match self {
            Self::Timeout => MODEL_TIMEOUT,
            Self::ConnectTimeout => MODEL_CONNECT_TIMEOUT,
            Self::Connection => MODEL_CONNECTION_FAILED,
            Self::Interrupted => MODEL_RESPONSE_INTERRUPTED,
            Self::InvalidResponse => "MODEL_RESPONSE_TOO_LARGE",
            Self::Configuration => "MODEL_TRANSPORT_INVALID",
            Self::PermissionDenied => "ARCHIVE_MODEL_PERMISSION_DENIED",
        }
    }
}

pub trait ModelTransport: Sync {
    fn check_access(&self) -> Result<(), ReportError> {
        Ok(())
    }
    fn prepare(&self) -> Result<(), ReportError> {
        Ok(())
    }
    fn before_send(&self) -> Result<(), ReportError> {
        Ok(())
    }
    fn send(&self, request: &[u8], timeout: Duration) -> Result<HttpResponse, TransportFailure>;
}

pub struct HttpTransport {
    client: OnceLock<Client>,
    endpoint: String,
    api_key: String,
    http_proxy: String,
    https_proxy: String,
    magpie_model: Option<String>,
}

impl HttpTransport {
    pub fn new(config: &AppConfig) -> Self {
        let local = config.llm.local_magpie;
        Self {
            client: OnceLock::new(),
            endpoint: config.endpoint(),
            // 代理本身在回环地址上，不继承上游密钥或二次经过系统/配置代理。
            api_key: if local {
                String::new()
            } else {
                config.api_key().into()
            },
            http_proxy: if local {
                String::new()
            } else {
                config.proxy_http.clone()
            },
            https_proxy: if local {
                String::new()
            } else {
                config.proxy_https.clone()
            },
            magpie_model: local.then(|| config.llm.model_id.clone()),
        }
    }
}

impl ModelTransport for HttpTransport {
    fn prepare(&self) -> Result<(), ReportError> {
        if self.client.get().is_some() {
            return Ok(());
        }
        if self.magpie_model.is_none() && self.api_key.is_empty() {
            return Err(ReportError::new(
                "MODEL_CREDENTIAL_MISSING",
                "缺少模型服务凭据",
            ));
        }
        let error = || ReportError::new("MODEL_TRANSPORT_INVALID", "模型地址或代理配置无效");
        let mut builder = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .redirect(Policy::none())
            .retry(retry::never())
            .no_proxy();
        if !self.http_proxy.is_empty() {
            builder = builder.proxy(reqwest::Proxy::http(&self.http_proxy).map_err(|_| error())?);
        }
        if !self.https_proxy.is_empty() {
            builder = builder.proxy(reqwest::Proxy::https(&self.https_proxy).map_err(|_| error())?);
        }
        if !valid_endpoint_url(&self.endpoint) {
            return Err(error());
        }
        let client = builder.build().map_err(|_| error())?;
        if let Some(model) = &self.magpie_model {
            magpie::check(&client, model)?;
        }
        let _ = self.client.set(client);
        Ok(())
    }
    fn send(&self, request: &[u8], timeout: Duration) -> Result<HttpResponse, TransportFailure> {
        let post = self
            .client
            .get()
            .ok_or(TransportFailure::Configuration)?
            .post(&self.endpoint);
        let post = if self.magpie_model.is_some() {
            post
        } else {
            post.bearer_auth(&self.api_key)
        };
        let response = post
            .header("Content-Type", "application/json")
            .timeout(timeout)
            .body(request.to_vec())
            .send()
            .map_err(|error| {
                if error.is_timeout() && error.is_connect() {
                    TransportFailure::ConnectTimeout
                } else if error.is_timeout() {
                    TransportFailure::Timeout
                } else if error.is_connect() {
                    TransportFailure::Connection
                } else if error.is_builder() {
                    TransportFailure::Configuration
                } else {
                    TransportFailure::Interrupted
                }
            })?;
        let status = response.status().as_u16();
        let mut body = Vec::new();
        response
            .take(MAX_HTTP_RESPONSE_BYTES as u64 + 1)
            .read_to_end(&mut body)
            .map_err(|_| TransportFailure::Interrupted)?;
        if body.len() > MAX_HTTP_RESPONSE_BYTES {
            return Err(TransportFailure::InvalidResponse);
        }
        Ok(HttpResponse { status, body })
    }
}
