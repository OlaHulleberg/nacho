use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use nacho_contracts::protocol::{RpcRequest, RpcResponse};
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiSnapshot, UiUpdateReq, UiUpdateRes};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

pub const DEFAULT_LOCAL_RPC_URL: &str = "http://127.0.0.1:7420/rpc";
pub const DEFAULT_REMOTE_SESSION_ID: &str = "default";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndpointKind {
    Local(String),
    RemoteHttp {
        base_url: String,
        session_id: String,
    },
}

impl EndpointKind {
    pub fn default_local() -> Self {
        Self::Local(DEFAULT_LOCAL_RPC_URL.to_owned())
    }

    pub fn from_input(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Self::default_local();
        }
        let lower = trimmed.to_ascii_lowercase();
        let is_loopback = lower.contains("127.0.0.1") || lower.contains("localhost");
        if !is_loopback && !lower.ends_with("/rpc") && !lower.ends_with("/ws") {
            return Self::RemoteHttp {
                base_url: trimmed.to_owned(),
                session_id: DEFAULT_REMOTE_SESSION_ID.to_owned(),
            };
        }
        Self::Local(trimmed.to_owned())
    }

    pub fn ws_url(&self) -> Option<String> {
        match self {
            Self::Local(url) => ws_url_for_local(url),
            Self::RemoteHttp { .. } => None,
        }
    }
}

pub fn ws_url_for_local(rpc_url: &str) -> Option<String> {
    let trimmed = rpc_url.trim();
    let (scheme, rest) = if let Some(rest) = trimmed.strip_prefix("http://") {
        ("ws://", rest)
    } else if let Some(rest) = trimmed.strip_prefix("https://") {
        ("wss://", rest)
    } else if let Some(rest) = trimmed.strip_prefix("ws://") {
        ("ws://", rest)
    } else {
        let rest = trimmed.strip_prefix("wss://")?;
        ("wss://", rest)
    };
    let base = rest.trim_end_matches('/');
    let base = base.strip_suffix("/rpc").unwrap_or(base);
    let base = base.strip_suffix("/ws").unwrap_or(base);
    if base.is_empty() {
        return None;
    }
    Some(format!("{scheme}{base}/ws"))
}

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

pub struct NachoClient {
    http: reqwest::Client,
    next_id: AtomicU64,
}

impl Default for NachoClient {
    fn default() -> Self {
        Self::new()
    }
}

impl NachoClient {
    pub fn new() -> Self {
        Self {
            http: reqwest::Client::new(),
            next_id: AtomicU64::new(1),
        }
    }

    fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    pub async fn get_ui_snapshot(&self, endpoint: &EndpointKind) -> Result<UiSnapshot, ClientError> {
        match endpoint {
            EndpointKind::Local(url) => self.rpc_call(url, "nacho/ui/snapshot", json!({})).await,
            EndpointKind::RemoteHttp {
                base_url,
                session_id,
            } => {
                let url = remote_url(base_url, session_id, "ui");
                self.get_json(&url).await
            }
        }
    }

    pub async fn get_ui_update(
        &self,
        endpoint: &EndpointKind,
        since_version: Option<u64>,
    ) -> Result<UiUpdateRes, ClientError> {
        let res = match endpoint {
            EndpointKind::Local(url) => {
                let req = UiUpdateReq {
                    since_version,
                    include_surfaces: Some(false),
                };
                self.rpc_call(url, "nacho/ui/update", req).await
            }
            EndpointKind::RemoteHttp {
                base_url,
                session_id,
            } => {
                let suffix = match since_version {
                    Some(v) if v > 0 => format!("ui/update?since={v}"),
                    _ => "ui/update".to_owned(),
                };
                let url = remote_url(base_url, session_id, &suffix);
                self.get_json(&url).await
            }
        };
        match res {
            Err(ClientError::Rpc { code: -32601, .. })
            | Err(ClientError::HttpStatus { status: 404, .. }) => {
                let snapshot = self.get_ui_snapshot(endpoint).await?;
                Ok(UiUpdateRes::Snapshot {
                    snapshot: Box::new(snapshot),
                })
            }
            other => other,
        }
    }

    pub async fn dispatch_ui_action(
        &self,
        endpoint: &EndpointKind,
        req: &UiActionReq,
    ) -> Result<UiActionRes, ClientError> {
        match endpoint {
            EndpointKind::Local(url) => self.rpc_call(url, "nacho/ui/action", req).await,
            EndpointKind::RemoteHttp {
                base_url,
                session_id,
            } => {
                let url = remote_url(base_url, session_id, "ui/action");
                self.post_json(&url, req).await
            }
        }
    }

    async fn rpc_call<P: Serialize, R: DeserializeOwned>(
        &self,
        url: &str,
        method: &str,
        params: P,
    ) -> Result<R, ClientError> {
        let params_val =
            serde_json::to_value(params).map_err(|e| ClientError::Decode(e.to_string()))?;
        let req = build_rpc_request(self.alloc_id(), method, params_val);
        let resp: RpcResponse = self.post_json(url, &req).await?;
        parse_rpc_response(resp)
    }

    async fn get_json<R: DeserializeOwned>(&self, url: &str) -> Result<R, ClientError> {
        let response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| ClientError::Network(e.to_string()))?;
        decode_http_json(response).await
    }

    async fn post_json<B: Serialize, R: DeserializeOwned>(
        &self,
        url: &str,
        body: &B,
    ) -> Result<R, ClientError> {
        let response = self
            .http
            .post(url)
            .json(body)
            .send()
            .await
            .map_err(|e| ClientError::Network(e.to_string()))?;
        decode_http_json(response).await
    }
}

async fn decode_http_json<R: DeserializeOwned>(
    response: reqwest::Response,
) -> Result<R, ClientError> {
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|e| ClientError::Network(e.to_string()))?;
    if !status.is_success() {
        return Err(ClientError::HttpStatus {
            status: status.as_u16(),
            body: text,
        });
    }
    serde_json::from_str(&text).map_err(|e| ClientError::Decode(e.to_string()))
}

pub fn build_rpc_request(id: u64, method: &str, params: Value) -> RpcRequest {
    RpcRequest {
        jsonrpc: "2.0".to_owned(),
        id: Some(Value::from(id)),
        method: method.to_owned(),
        params,
    }
}

pub fn parse_rpc_response<T: DeserializeOwned>(resp: RpcResponse) -> Result<T, ClientError> {
    if let Some(err) = resp.error {
        return Err(ClientError::Rpc {
            code: err.code,
            message: err.message,
        });
    }
    let result = resp.result.unwrap_or(Value::Null);
    serde_json::from_value(result).map_err(|e| ClientError::Decode(e.to_string()))
}

pub fn remote_url(base_url: &str, session_id: &str, suffix: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    let tail = suffix.trim_start_matches('/');
    format!("{trimmed}/sessions/{session_id}/{tail}")
}
