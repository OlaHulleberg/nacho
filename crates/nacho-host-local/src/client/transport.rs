use std::path::Path;
use std::sync::Arc;

use nacho_contracts::services;
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiSnapshot, UiUpdateReq, UiUpdateRes};
use nacho_kernel::{Kernel, Payload};
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;

use super::{ClientError, EndpointKind, NachoClient, remote_url, send_json};

fn update_request(since_version: Option<u64>) -> UiUpdateReq {
    UiUpdateReq { since_version, include_surfaces: Some(false) }
}

impl NachoClient {
    async fn fetch<R: DeserializeOwned>(
        &self,
        endpoint: &EndpointKind,
        method: &str,
        params: impl serde::Serialize,
        path: &str,
    ) -> Result<R, ClientError> {
        match endpoint {
            EndpointKind::Local(url) => self.rpc_call(url, method, params).await,
            EndpointKind::RemoteHttp { base_url, session_id } => {
                let url = remote_url(base_url, session_id, path);
                send_json(self.request(Method::GET, &url)).await
            }
        }
    }

    pub async fn get_ui_snapshot(
        &self,
        endpoint: &EndpointKind,
    ) -> Result<UiSnapshot, ClientError> {
        self.fetch(endpoint, "nacho/ui/snapshot", json!({}), "ui").await
    }

    pub async fn get_ui_update(
        &self,
        endpoint: &EndpointKind,
        since_version: Option<u64>,
    ) -> Result<UiUpdateRes, ClientError> {
        let path = match since_version {
            Some(v) if v > 0 => format!("ui/update?since={v}"),
            _ => "ui/update".to_owned(),
        };
        let req = update_request(since_version);
        match self.fetch(endpoint, "nacho/ui/update", req, &path).await {
            Err(ClientError::Rpc { code: -32601, .. })
            | Err(ClientError::HttpStatus { status: 404, .. }) => Ok(UiUpdateRes::Snapshot {
                snapshot: Box::new(self.get_ui_snapshot(endpoint).await?),
            }),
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
            EndpointKind::RemoteHttp { base_url, session_id } => {
                let url = remote_url(base_url, session_id, "ui/action");
                send_json(self.request(Method::POST, &url).json(req)).await
            }
        }
    }
}

#[derive(Clone)]
pub enum UiTransport {
    InProcess { kernel: Kernel },
    Remote { client: Arc<NachoClient>, endpoint: EndpointKind },
}

async fn query<R: DeserializeOwned>(
    kernel: &Kernel,
    method: &str,
    params: impl serde::Serialize,
) -> Result<R, ClientError> {
    let req = Payload::json(&params)?;
    let payload = kernel.call_service(services::UI, method, req).await?;
    decode(payload)
}

fn decode<R: DeserializeOwned>(payload: Payload) -> Result<R, ClientError> {
    payload.parse_json().map_err(|err| ClientError::Decode(err.to_string()))
}

impl UiTransport {
    pub async fn get_ui_snapshot(&self) -> Result<UiSnapshot, ClientError> {
        match self {
            Self::InProcess { kernel } => {
                query(kernel, "get_snapshot", json!({ "include_surfaces": false })).await
            }
            Self::Remote { client, endpoint } => client.get_ui_snapshot(endpoint).await,
        }
    }

    pub async fn get_ui_update(&self, since: Option<u64>) -> Result<UiUpdateRes, ClientError> {
        match self {
            Self::InProcess { kernel } => query(kernel, "get_update", update_request(since)).await,
            Self::Remote { client, endpoint } => client.get_ui_update(endpoint, since).await,
        }
    }

    pub async fn dispatch_ui_action(&self, req: &UiActionReq) -> Result<UiActionRes, ClientError> {
        match self {
            Self::InProcess { kernel } => decode(crate::dispatch_ui_action(kernel, req).await?),
            Self::Remote { client, endpoint } => client.dispatch_ui_action(endpoint, req).await,
        }
    }
}

pub async fn boot_in_process(
    db_path: Option<&Path>,
    safe_mode: bool,
    notify: impl Fn() -> bool + Send + 'static,
) -> Result<UiTransport, ClientError> {
    let (kernel, rpc) = crate::boot_full_kernel_with_options(db_path, safe_mode).await?;
    let mut notifications = rpc.subscribe_notifications();
    tokio::spawn(async move {
        loop {
            match notifications.recv().await {
                Ok(_) if !notify() => break,
                Ok(_) | Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
    });
    Ok(UiTransport::InProcess { kernel })
}
