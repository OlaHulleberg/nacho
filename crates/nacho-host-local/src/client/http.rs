use std::fmt;
#[cfg(feature = "desktop")]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(feature = "desktop")]
use nacho_contracts::protocol::{RpcRequest, RpcResponse};
#[cfg(feature = "desktop")]
use reqwest::{RequestBuilder, Url};
#[cfg(feature = "desktop")]
use serde::Serialize;
#[cfg(feature = "desktop")]
use serde::de::DeserializeOwned;
#[cfg(feature = "desktop")]
use serde_json::Value;

#[cfg(feature = "desktop")]
use super::EndpointKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    Network(String),
    HttpStatus { status: u16, body: String },
    Decode(String),
    Rpc { code: i32, message: String },
    Kernel(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(msg) => write!(f, "network error: {msg}"),
            Self::HttpStatus { status, body } => write!(f, "http {status}: {body}"),
            Self::Decode(msg) => write!(f, "decode error: {msg}"),
            Self::Rpc { code, message } => write!(f, "rpc error ({code}): {message}"),
            Self::Kernel(msg) => write!(f, "kernel error: {msg}"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<reqwest::Error> for ClientError {
    fn from(err: reqwest::Error) -> Self {
        Self::Network(err.to_string())
    }
}

impl From<serde_json::Error> for ClientError {
    fn from(err: serde_json::Error) -> Self {
        Self::Decode(err.to_string())
    }
}

impl From<nacho_kernel::KernelError> for ClientError {
    fn from(err: nacho_kernel::KernelError) -> Self {
        Self::Kernel(err.to_string())
    }
}

#[cfg(feature = "desktop")]
pub(super) fn http_url(raw: &str) -> Option<Url> {
    let mut url = Url::parse(raw).ok()?;
    match url.scheme() {
        "ws" => url.set_scheme("http").ok()?,
        "wss" => url.set_scheme("https").ok()?,
        _ => {}
    }
    Some(url)
}

#[cfg(feature = "desktop")]
pub struct NachoClient {
    pub(super) http: reqwest::Client,
    next_id: AtomicU64,
    bearer: Option<(Url, String)>,
}

#[cfg(feature = "desktop")]
impl Default for NachoClient {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "desktop")]
impl NachoClient {
    pub fn new() -> Self {
        Self { http: reqwest::Client::new(), next_id: AtomicU64::new(1), bearer: None }
    }

    pub fn for_remote(endpoint: &EndpointKind) -> Self {
        let token = ["NACHO_REMOTE_TOKEN", "NACHO_DEVICE_TOKEN"]
            .into_iter()
            .filter_map(|name| std::env::var(name).ok())
            .find(|token| !token.trim().is_empty());
        match token {
            Some(token) => Self::new().with_bearer_token(endpoint, token),
            None => Self::new(),
        }
    }

    pub fn with_bearer_token(mut self, endpoint: &EndpointKind, token: String) -> Self {
        self.bearer = http_url(endpoint.display_url()).map(|url| (url, token));
        self
    }

    pub(super) fn token_for(&self, url: &str) -> Option<&str> {
        let (base, token) = self.bearer.as_ref()?;
        (Url::parse(url).ok()?.origin() == base.origin()).then_some(token)
    }

    pub fn request(&self, method: reqwest::Method, url: &str) -> RequestBuilder {
        let request = self.http.request(method, url);
        match self.token_for(url) {
            Some(token) => request.bearer_auth(token),
            None => request,
        }
    }

    pub async fn rpc_call<P: Serialize, R: DeserializeOwned>(
        &self,
        url: &str,
        method: &str,
        params: P,
    ) -> Result<R, ClientError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = build_rpc_request(id, method, serde_json::to_value(params)?);
        let resp = send_json(self.request(reqwest::Method::POST, url).json(&req)).await?;
        parse_rpc_response(resp)
    }
}

#[cfg(feature = "desktop")]
pub async fn send_json<R: DeserializeOwned>(request: RequestBuilder) -> Result<R, ClientError> {
    let response = request.send().await?;
    let status = response.status();
    let body = response.text().await?;
    if !status.is_success() {
        return Err(ClientError::HttpStatus { status: status.as_u16(), body });
    }
    Ok(serde_json::from_str(&body)?)
}

#[cfg(feature = "desktop")]
pub fn build_rpc_request(id: u64, method: &str, params: Value) -> RpcRequest {
    RpcRequest {
        jsonrpc: "2.0".to_owned(),
        id: Some(Value::from(id)),
        method: method.to_owned(),
        params,
    }
}

#[cfg(feature = "desktop")]
pub fn parse_rpc_response<T: DeserializeOwned>(resp: RpcResponse) -> Result<T, ClientError> {
    if let Some(err) = resp.error {
        return Err(ClientError::Rpc { code: err.code, message: err.message });
    }
    let result = resp.result.unwrap_or(Value::Null);
    Ok(serde_json::from_value(result)?)
}
