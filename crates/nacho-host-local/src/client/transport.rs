#[cfg(feature = "desktop")]
use std::path::Path;
use std::sync::Arc;

use nacho_contracts::services;
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiClientContext, UiSnapshot, UiUpdateRes};
use nacho_kernel::{Kernel, Payload, ServiceOutput};
use serde::de::DeserializeOwned;
use serde_json::json;
#[cfg(feature = "desktop")]
use tokio::sync::broadcast::error::RecvError;

use super::ClientError;
#[cfg(feature = "desktop")]
use super::{EndpointKind, NachoClient};
use crate::ui_client;

#[derive(Clone)]
pub enum UiTransport {
    InProcess {
        kernel: Kernel,
    },
    #[cfg(feature = "desktop")]
    Remote {
        client: Arc<NachoClient>,
        endpoint: EndpointKind,
    },
}

async fn query<R: DeserializeOwned + Clone + Send + Sync + 'static>(
    kernel: &Kernel,
    method: &str,
    params: impl serde::Serialize,
) -> Result<R, ClientError> {
    let req = Payload::json(&params)?;
    match kernel.call_service_native(services::UI, method, req).await? {
        ServiceOutput::Native(val) => match val.downcast::<R>() {
            Ok(arc) => Ok(Arc::try_unwrap(arc).unwrap_or_else(|a| (*a).clone())),
            Err(_) => Err(ClientError::Decode("unexpected native UI response type".to_owned())),
        },
        ServiceOutput::Payload(payload) => decode(payload),
    }
}

fn decode<R: DeserializeOwned>(payload: Payload) -> Result<R, ClientError> {
    payload
        .parse_json()
        .map_err(|err| ClientError::Decode(err.to_string()))
}

impl UiTransport {
    pub async fn get_ui_snapshot(&self) -> Result<UiSnapshot, ClientError> {
        self.snapshot(None).await
    }

    pub async fn get_ui_snapshot_with_context(
        &self,
        client: &UiClientContext,
    ) -> Result<UiSnapshot, ClientError> {
        self.snapshot(Some(client)).await
    }

    async fn snapshot(&self, context: Option<&UiClientContext>) -> Result<UiSnapshot, ClientError> {
        match self {
            Self::InProcess { kernel } => {
                let req = ui_client::request(json!({ "include_surfaces": false }), context);
                query(kernel, "get_snapshot", req).await
            }
            #[cfg(feature = "desktop")]
            Self::Remote { client, endpoint } => client.ui(endpoint, context).snapshot().await,
        }
    }

    pub async fn get_ui_update(&self, since: Option<u64>) -> Result<UiUpdateRes, ClientError> {
        self.update(since, None).await
    }

    pub async fn get_ui_update_with_context(
        &self,
        since: Option<u64>,
        client: &UiClientContext,
    ) -> Result<UiUpdateRes, ClientError> {
        self.update(since, Some(client)).await
    }

    async fn update(
        &self,
        since: Option<u64>,
        context: Option<&UiClientContext>,
    ) -> Result<UiUpdateRes, ClientError> {
        match self {
            Self::InProcess { kernel } => {
                let req = ui_client::request(ui_client::update_request(since), context);
                query(kernel, "get_update", req).await
            }
            #[cfg(feature = "desktop")]
            Self::Remote { client, endpoint } => client.ui(endpoint, context).update(since).await,
        }
    }

    pub async fn dispatch_ui_action(&self, req: &UiActionReq) -> Result<UiActionRes, ClientError> {
        self.action(req, None).await
    }

    pub async fn dispatch_ui_action_with_context(
        &self,
        req: &UiActionReq,
        client: &UiClientContext,
    ) -> Result<UiActionRes, ClientError> {
        self.action(req, Some(client)).await
    }

    pub(super) async fn action(
        &self,
        req: &UiActionReq,
        context: Option<&UiClientContext>,
    ) -> Result<UiActionRes, ClientError> {
        match self {
            Self::InProcess { kernel } => {
                decode(crate::server::dispatch_client_action(kernel, req, context).await?)
            }
            #[cfg(feature = "desktop")]
            Self::Remote { client, endpoint } => client.ui(endpoint, context).action(req).await,
        }
    }
}

#[cfg(feature = "desktop")]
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
