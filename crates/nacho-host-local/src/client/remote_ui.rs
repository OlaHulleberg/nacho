use nacho_contracts::ui::{UiActionReq, UiActionRes, UiClientContext, UiSnapshot, UiUpdateRes};
use reqwest::Method;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use super::{ClientError, EndpointKind, NachoClient, remote_url, send_json};
use crate::ui_client;

pub(super) struct RemoteUi<'a> {
    client: &'a NachoClient,
    endpoint: &'a EndpointKind,
    context: Option<&'a UiClientContext>,
}

impl NachoClient {
    pub(super) fn ui<'a>(
        &'a self,
        endpoint: &'a EndpointKind,
        context: Option<&'a UiClientContext>,
    ) -> RemoteUi<'a> {
        RemoteUi {
            client: self,
            endpoint,
            context,
        }
    }

    pub async fn get_ui_snapshot(
        &self,
        endpoint: &EndpointKind,
    ) -> Result<UiSnapshot, ClientError> {
        self.ui(endpoint, None).snapshot().await
    }

    pub async fn get_ui_update(
        &self,
        endpoint: &EndpointKind,
        since_version: Option<u64>,
    ) -> Result<UiUpdateRes, ClientError> {
        self.ui(endpoint, None).update(since_version).await
    }

    pub async fn dispatch_ui_action(
        &self,
        endpoint: &EndpointKind,
        req: &UiActionReq,
    ) -> Result<UiActionRes, ClientError> {
        self.ui(endpoint, None).action(req).await
    }
}

impl RemoteUi<'_> {
    async fn call<R: DeserializeOwned>(
        &self,
        rpc_method: &str,
        method: Method,
        path: &str,
        params: impl Serialize,
    ) -> Result<R, ClientError> {
        match self.endpoint {
            EndpointKind::Local(url) => {
                let input = ui_client::request(params, self.context);
                self.client.rpc_call(url, rpc_method, input).await
            }
            EndpointKind::RemoteHttp {
                base_url,
                session_id,
            } => {
                let url = remote_url(base_url, session_id, path);
                let mut request = self.client.request(method.clone(), &url);
                if method == Method::POST {
                    request = request.json(&params);
                }
                send_json(ui_client::with_header(request, self.context)?).await
            }
        }
    }

    pub(super) async fn snapshot(&self) -> Result<UiSnapshot, ClientError> {
        self.call("nacho/ui/snapshot", Method::GET, "ui", json!({}))
            .await
    }

    pub(super) async fn update(&self, since: Option<u64>) -> Result<UiUpdateRes, ClientError> {
        let path = match since {
            Some(v) if v > 0 => format!("ui/update?since={v}"),
            _ => "ui/update".to_owned(),
        };
        let req = ui_client::update_request(since);
        match self.call("nacho/ui/update", Method::GET, &path, req).await {
            Err(ClientError::Rpc { code: -32601, .. })
            | Err(ClientError::HttpStatus { status: 404, .. }) => Ok(UiUpdateRes::Snapshot {
                snapshot: Box::new(self.snapshot().await?),
            }),
            other => other,
        }
    }

    pub(super) async fn action(&self, req: &UiActionReq) -> Result<UiActionRes, ClientError> {
        self.call("nacho/ui/action", Method::POST, "ui/action", req)
            .await
    }
}
