use std::sync::Arc;

use nacho_contracts::protocol::{RpcNotification, RpcRequest};
use nacho_kernel::Kernel;
use rpc_acp::{AcpConnection, RpcAcpPlugin};
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinSet;

pub(crate) struct Wire {
    kernel: Kernel,
    connection: Arc<AcpConnection>,
    legacy: broadcast::Receiver<RpcNotification>,
    tasks: JoinSet<()>,
    pub(super) outgoing: mpsc::Sender<String>,
}

impl Wire {
    pub(crate) fn new(kernel: Kernel, rpc: Arc<RpcAcpPlugin>) -> (Self, mpsc::Receiver<String>) {
        let (outgoing, outbox) = mpsc::channel(super::OUTBOX_CAPACITY);
        let legacy = rpc.subscribe_notifications();
        let connection = AcpConnection::new(rpc, outgoing.clone());
        (
            Self {
                kernel,
                connection,
                legacy,
                tasks: JoinSet::new(),
                outgoing,
            },
            outbox,
        )
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn input_closed(&self) {
        self.connection.input_closed();
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn idle(&self) -> bool {
        self.tasks.is_empty()
    }

    pub(crate) fn receive(&mut self, bytes: &[u8], limit: Option<usize>) -> Option<String> {
        let message = match serde_json::from_slice::<Value>(bytes) {
            Ok(message) => message,
            Err(err) => {
                return serde_json::to_string(&super::parse_error_response(&err.to_string())).ok();
            }
        };
        if self.connection.negotiate(&message) {
            self.tasks.spawn(self.connection.accept(message));
            return None;
        }
        let respond = message.get("id").is_some();
        let request = match serde_json::from_value::<RpcRequest>(message) {
            Ok(request) => request,
            Err(err) => {
                return respond
                    .then(|| {
                        serde_json::to_string(&super::parse_error_response(&err.to_string())).ok()
                    })
                    .flatten();
            }
        };
        if limit.is_some_and(|n| self.tasks.len() >= n) {
            let failure = super::internal_failure(request.id, "Too many requests in flight");
            return respond
                .then(|| serde_json::to_string(&failure).ok())
                .flatten();
        }
        let kernel = self.kernel.clone();
        let channel = self.outgoing.clone();
        self.tasks.spawn(async move {
            let response = super::dispatch_via_kernel(&kernel, request).await;
            if respond && let Ok(text) = serde_json::to_string(&response) {
                let _ = channel.send(text).await;
            }
        });
        None
    }

    pub(crate) async fn progress(&mut self) -> Option<String> {
        tokio::select! {
            _=self.tasks.join_next(), if !self.tasks.is_empty()=>None,
            event=self.legacy.recv(), if !self.connection.negotiated()=>legacy(event),
            else=>std::future::pending().await,
        }
    }
}

fn legacy(event: Result<RpcNotification, broadcast::error::RecvError>) -> Option<String> {
    match event {
        Ok(item) if item.params["topic"]==nacho_contracts::topics::DECISIONS_UPDATED=>None,
        Ok(item)=>serde_json::to_string(&item).ok(),
        Err(broadcast::error::RecvError::Lagged(missed))=>Some(json!({
            "jsonrpc":"2.0","method":"session/update","params":{"topic":"stream.gap","data":{"missed":missed}}
        }).to_string()),
        Err(broadcast::error::RecvError::Closed)=>None,
    }
}
