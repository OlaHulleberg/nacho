use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;

use crate::client::{self, ClientError, NachoClient, WatchEvent, WatchOptions};
pub use crate::client::{LaunchMode, UiTransport, default_db_path, parse_launch_args};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshSignal {
    Event,
    ActionFinished(u64),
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
            let client = Arc::new(NachoClient::for_remote(&endpoint));
            let watcher = Arc::clone(&client);
            let url = endpoint.ws_url();
            tokio::spawn(async move {
                let options = WatchOptions {
                    retry: Duration::from_millis(800),
                    max_retry: Duration::from_millis(800),
                    poll: Duration::from_millis(750),
                    poll_immediately: true,
                };
                let notify = |event: WatchEvent<'_>| {
                    if !matches!(event, WatchEvent::Connected) {
                        let _ = notify_tx.send(RefreshSignal::Event);
                    }
                };
                tokio::select! {
                    _ = notify_tx.closed() => {},
                    _ = watcher.watch(url.as_deref(), options, notify) => {},
                }
            });
            Ok(UiTransport::Remote { client, endpoint })
        }
    }
}

pub async fn boot_in_process(
    db_path: Option<PathBuf>,
    safe_mode: bool,
    notify_tx: mpsc::UnboundedSender<RefreshSignal>,
) -> Result<UiTransport, ClientError> {
    client::boot_in_process(db_path.as_deref(), safe_mode, move || {
        notify_tx.send(RefreshSignal::Event).is_ok()
    })
    .await
}
