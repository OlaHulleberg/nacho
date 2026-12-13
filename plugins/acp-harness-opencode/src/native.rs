use std::sync::Mutex;

use nacho_contracts::acp_remote::{RegisterAcpHarnessReq, UnregisterAcpHarnessReq};
use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};

use crate::{HARNESS_ID, ID, REQUIRES, VERSION, profile};

#[derive(Default)]
pub struct AcpHarnessOpencodePlugin {
    ctx: Mutex<Option<Context>>,
}

impl AcpHarnessOpencodePlugin {
    pub fn new() -> Self {
        Self::default()
    }
}

impl PluginInstance for AcpHarnessOpencodePlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(crate::ICON_SVG)
    }

    fn describe(&self) -> Manifest {
        Manifest {
            id: ID.to_owned(),
            version: VERSION.to_owned(),
            provides: Vec::new(),
            requires: REQUIRES.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let req = RegisterAcpHarnessReq { harness: profile() };
            let payload = Payload::json(&req)?;
            let _ = ctx
                .call_service(services::ACP_REMOTE, "register_harness", payload)
                .await;
            *self.ctx.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctx);
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let ctx = self.ctx.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(ctx) = ctx {
                let unreg = UnregisterAcpHarnessReq {
                    id: HARNESS_ID.to_owned(),
                };
                if let Ok(p) = Payload::json(&unreg) {
                    let _ = ctx
                        .call_service(services::ACP_REMOTE, "unregister_harness", p)
                        .await;
                }
            }
            Ok(())
        })
    }
}
