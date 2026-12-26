use crate::{
    config::{valid_endpoint_url, AppConfig, ModelRoute},
    types::MAX_HTTP_RESPONSE_BYTES,
    ReportError, MODEL_CONNECTION_FAILED, MODEL_CONNECT_TIMEOUT, MODEL_RESPONSE_INTERRUPTED,
    MODEL_TIMEOUT,
};
use reqwest::{
    blocking::{Client, Response},
    redirect::Policy,
    retry,
};
use std::{io::Read, sync::OnceLock, time::Duration};

#[cfg(test)]
mod tests;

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
    route: Result<ModelRoute<String>, ReportError>,
}

impl HttpTransport {
    pub fn new(config: &AppConfig) -> Self {
        Self {
            client: OnceLock::new(),
            endpoint: config.endpoint(),
            // 只读历史与离线预览无需网络。直到 prepare 才报告无效路由。
            route: config.model_route(),
        }
    }
}

impl ModelTransport for HttpTransport {
    fn prepare(&self) -> Result<(), ReportError> {
        if self.client.get().is_some() {
            return Ok(());
        }
        let error = || ReportError::new("MODEL_TRANSPORT_INVALID", "模型地址或代理配置无效");
        let route = self.route.as_ref().map_err(|_| error())?;
        if route.missing_credential() {
            return Err(ReportError::new(
                "MODEL_CREDENTIAL_MISSING",
                "缺少模型服务凭据",
            ));
        }
        let mut builder = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .redirect(Policy::none())
            .retry(retry::never())
            .no_proxy();
        if let ModelRoute::Gateway {
            http_proxy,
            https_proxy,
            ..
        } = route
        {
            if !http_proxy.is_empty() {
                builder = builder.proxy(reqwest::Proxy::http(http_proxy).map_err(|_| error())?);
            }
            if !https_proxy.is_empty() {
                builder = builder.proxy(reqwest::Proxy::https(https_proxy).map_err(|_| error())?);
            }
        }
        if !valid_endpoint_url(&self.endpoint) {
            return Err(error());
        }
        let client = builder.build().map_err(|_| error())?;
        if let ModelRoute::Magpie {
            catalog_url,
            model,
            native_endpoint,
        } = route
        {
            check_catalog(&client, catalog_url, model, native_endpoint)?;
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
        let post = match &self.route {
            Ok(ModelRoute::Gateway { api_key, .. }) => post.bearer_auth(api_key),
            Ok(ModelRoute::Magpie { .. }) => post,
            Err(_) => return Err(TransportFailure::Configuration),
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
        let body = read_body(
            response,
            || TransportFailure::Interrupted,
            || TransportFailure::InvalidResponse,
        )?;
        Ok(HttpResponse { status, body })
    }
}

fn read_body<E>(
    response: Response,
    interrupted: impl FnOnce() -> E,
    oversized: impl FnOnce() -> E,
) -> Result<Vec<u8>, E> {
    // 读取额外一字节以区分恰好达到上限与被截断，不能只依赖 Content-Length。
    let mut body = Vec::new();
    response
        .take(MAX_HTTP_RESPONSE_BYTES as u64 + 1)
        .read_to_end(&mut body)
        .map_err(|_| interrupted())?;
    if body.len() > MAX_HTTP_RESPONSE_BYTES {
        return Err(oversized());
    }
    Ok(body)
}

fn check_catalog(client: &Client, url: &str, model: &str, native: &str) -> Result<(), ReportError> {
    #[derive(serde::Deserialize)]
    struct Catalog {
        data: Vec<Model>,
    }

    #[derive(serde::Deserialize)]
    struct Model {
        id: String,
        #[serde(default)]
        native_endpoints: Vec<String>,
    }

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
    let bytes = read_body(response, unavailable, invalid)?;
    let catalog: Catalog = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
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
