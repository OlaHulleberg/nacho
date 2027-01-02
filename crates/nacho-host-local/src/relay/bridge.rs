use super::{RelayFrame, TIMEOUT, relay_error};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use nacho_contracts::plugin_abi::PluginCallReq;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde::Deserialize;
use tokio::sync::{mpsc, oneshot, watch};

pub(super) type Reply = oneshot::Sender<Result<Payload, KernelError>>;

pub(super) enum Outbound {
    Frame(RelayFrame),
    Call(PluginCallReq, Reply),
}

#[derive(Deserialize)]
struct RemoteEvent {
    topic: String,
    content_type: String,
    body_base64: String,
}

pub(super) struct RelayBridgePlugin {
    pub link: watch::Sender<Option<mpsc::Sender<Outbound>>>,
}

impl RelayBridgePlugin {
    pub fn new() -> Self {
        Self {
            link: watch::Sender::new(None),
        }
    }

    async fn forward(&self, method: &str, input: Payload) -> Result<Payload, KernelError> {
        let link = self
            .link
            .borrow()
            .clone()
            .ok_or_else(|| relay_error("device disconnected"))?;
        match method {
            "call_remote" => {
                let request: PluginCallReq = input.parse_json()?;
                STANDARD.decode(&request.body_base64).map_err(relay_error)?;
                let (reply, result) = oneshot::channel();
                link.send(Outbound::Call(request, reply))
                    .await
                    .map_err(relay_error)?;
                result.await.map_err(relay_error)?
            }
            "emit_remote" => {
                let RemoteEvent {
                    topic,
                    content_type,
                    body_base64,
                } = input.parse_json()?;
                STANDARD.decode(&body_base64).map_err(relay_error)?;
                let frame = RelayFrame::Emit {
                    topic,
                    content_type,
                    body_base64,
                };
                link.send(Outbound::Frame(frame))
                    .await
                    .map_err(relay_error)?;
                Ok(Payload::empty())
            }
            _ => Err(KernelError::plugin("unknown_method", method)),
        }
    }
}

impl PluginInstance for RelayBridgePlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "nacho.host.relay".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            provides: vec!["service.relay".into()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service("service.relay")?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            tokio::time::timeout(TIMEOUT, self.forward(method, input))
                .await
                .map_err(|_| KernelError::plugin("timeout", "remote request timed out"))?
        })
    }
}
