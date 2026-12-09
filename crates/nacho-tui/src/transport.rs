use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use nacho_contracts::services;
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiSnapshot, UiUpdateReq, UiUpdateRes};
use nacho_kernel::{Kernel, Payload};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc;

use crate::client::{ClientError, EndpointKind, NachoClient};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshSignal {
    Event,
    ActionFinished,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchMode {
    InProcess {
        db_path: Option<PathBuf>,
        safe_mode: bool,
    },
    Remote(EndpointKind),
}

pub fn default_db_path() -> Option<PathBuf> {
    let data_dir = std::env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .map(|home| PathBuf::from(home).join(".local").join("share"))
        })?;
    let db_path = data_dir.join("nacho").join("nacho.sqlite");
    let parent = db_path.parent()?;
    std::fs::create_dir_all(parent).ok()?;
    Some(db_path)
}

pub fn parse_launch_args<I>(args: I) -> LaunchMode
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter();
    let mut selected: Option<LaunchMode> = None;
    let mut safe_mode = false;
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--remote" => {
                if let Some(url) = iter.next() {
                    selected = Some(LaunchMode::Remote(EndpointKind::from_input(&url)));
                }
            }
            "--db" => {
                if let Some(path) = iter.next() {
                    selected = Some(LaunchMode::InProcess {
                        db_path: Some(PathBuf::from(path)),
                        safe_mode,
                    });
                }
            }
            "--memory" => {
                selected = Some(LaunchMode::InProcess {
                    db_path: None,
                    safe_mode,
                });
            }
            "--safe-mode" => safe_mode = true,
            _ => {}
        }
    }
    match selected {
        Some(LaunchMode::InProcess { db_path, .. }) => LaunchMode::InProcess { db_path, safe_mode },
        Some(other) => other,
        None => LaunchMode::InProcess {
            db_path: default_db_path(),
            safe_mode,
        },
    }
}

#[derive(Clone)]
pub enum UiTransport {
    InProcess {
        kernel: Kernel,
    },
    Remote {
        client: Arc<NachoClient>,
        endpoint: EndpointKind,
    },
}

impl UiTransport {
    pub async fn get_ui_snapshot(&self) -> Result<UiSnapshot, ClientError> {
        match self {
            Self::InProcess { kernel } => {
                let req = Payload::json(&serde_json::json!({ "include_surfaces": false }))
                    .unwrap_or_else(|_| Payload::empty());
                let payload = kernel
                    .call_service(services::UI, "get_snapshot", req)
                    .await
                    .map_err(|err| ClientError::Kernel(err.to_string()))?;
                payload
                    .parse_json::<UiSnapshot>()
                    .map_err(|err| ClientError::Decode(err.to_string()))
            }
            Self::Remote { client, endpoint } => client.get_ui_snapshot(endpoint).await,
        }
    }

    pub async fn get_ui_update(
        &self,
        since_version: Option<u64>,
    ) -> Result<UiUpdateRes, ClientError> {
        match self {
            Self::InProcess { kernel } => {
                let req = Payload::json(&UiUpdateReq {
                    since_version,
                    include_surfaces: Some(false),
                })
                .unwrap_or_else(|_| Payload::empty());
                let payload = kernel
                    .call_service(services::UI, "get_update", req)
                    .await
                    .map_err(|err| ClientError::Kernel(err.to_string()))?;
                payload
                    .parse_json::<UiUpdateRes>()
                    .map_err(|err| ClientError::Decode(err.to_string()))
            }
            Self::Remote { client, endpoint } => {
                client.get_ui_update(endpoint, since_version).await
            }
        }
    }

    pub async fn dispatch_ui_action(&self, req: &UiActionReq) -> Result<UiActionRes, ClientError> {
        match self {
            Self::InProcess { kernel } => {
                let input =
                    Payload::json(req).map_err(|err| ClientError::Decode(err.to_string()))?;
                let payload = kernel
                    .call_service(services::UI, "dispatch_action", input)
                    .await
                    .map_err(|err| ClientError::Kernel(err.to_string()))?;
                payload
                    .parse_json::<UiActionRes>()
                    .map_err(|err| ClientError::Decode(err.to_string()))
            }
            Self::Remote { client, endpoint } => client.dispatch_ui_action(endpoint, req).await,
        }
    }
}

pub async fn connect(
    mode: LaunchMode,
    notify_tx: mpsc::UnboundedSender<RefreshSignal>,
) -> Result<UiTransport, ClientError> {
    match mode {
        LaunchMode::InProcess { db_path, safe_mode } => {
            boot_in_process(db_path, safe_mode, notify_tx).await
        }
        LaunchMode::Remote(endpoint) => {
            spawn_remote_watcher(endpoint.clone(), notify_tx);
            Ok(UiTransport::Remote {
                client: Arc::new(NachoClient::new()),
                endpoint,
            })
        }
    }
}

pub async fn boot_in_process(
    db_path: Option<PathBuf>,
    safe_mode: bool,
    notify_tx: mpsc::UnboundedSender<RefreshSignal>,
) -> Result<UiTransport, ClientError> {
    let (kernel, rpc) =
        nacho_host_local::boot_full_kernel_with_options(db_path.as_deref(), safe_mode)
            .await
            .map_err(|err| ClientError::Kernel(err.to_string()))?;
    let mut notifications = rpc.subscribe_notifications();
    tokio::spawn(async move {
        loop {
            match notifications.recv().await {
                Ok(_) => {
                    if notify_tx.send(RefreshSignal::Event).is_err() {
                        break;
                    }
                }
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
    });
    Ok(UiTransport::InProcess { kernel })
}

fn spawn_remote_watcher(endpoint: EndpointKind, notify_tx: mpsc::UnboundedSender<RefreshSignal>) {
    tokio::spawn(async move {
        if let Some(ws_url) = endpoint.ws_url() {
            watch_websocket(ws_url, notify_tx).await;
        } else {
            poll_remote(notify_tx).await;
        }
    });
}

async fn watch_websocket(ws_url: String, notify_tx: mpsc::UnboundedSender<RefreshSignal>) {
    loop {
        if let Ok((mut socket, _)) = tokio_tungstenite::connect_async(&ws_url).await {
            while let Some(Ok(_)) = socket.next().await {
                if notify_tx.send(RefreshSignal::Event).is_err() {
                    return;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(800)).await;
        if notify_tx.send(RefreshSignal::Event).is_err() {
            return;
        }
    }
}

async fn poll_remote(notify_tx: mpsc::UnboundedSender<RefreshSignal>) {
    let mut interval = tokio::time::interval(Duration::from_millis(750));
    loop {
        interval.tick().await;
        if notify_tx.send(RefreshSignal::Event).is_err() {
            return;
        }
    }
}
