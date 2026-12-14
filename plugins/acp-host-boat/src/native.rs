use std::sync::Mutex;

use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::Value;

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, SERVICE, VERSION};

pub struct AcpHostBoatNativePlugin {
    ctx: Mutex<Option<Context>>,
    #[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
    lifecycle: crate::LeaseLock,
}

impl AcpHostBoatNativePlugin {
    pub fn new() -> Self {
        Self {
            ctx: Mutex::new(None),
            #[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
            lifecycle: crate::LeaseLock::default(),
        }
    }

    fn context(&self) -> Result<Context, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| {
                KernelError::plugin("not_mounted", "acp-host-boat plugin is not mounted")
            })
    }
}

impl Default for AcpHostBoatNativePlugin {
    fn default() -> Self {
        Self::new()
    }
}

struct ContextHost {
    ctx: Context,
}

impl Host for ContextHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            let payload = Payload::json(&input).map_err(host_error)?;
            let response = ctx
                .call_service(service, method, payload)
                .await
                .map_err(host_error)?;
            response_json(&response)
        })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            let payload = Payload::json(&data).map_err(host_error)?;
            let _ = ctx.emit(topic, payload).await.map_err(host_error)?;
            Ok(())
        })
    }
}

impl PluginInstance for AcpHostBoatNativePlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(nacho_boat_client::ICON_SVG)
    }

    fn describe(&self) -> Manifest {
        Manifest {
            id: ID.to_owned(),
            version: VERSION.to_owned(),
            provides: PROVIDES.map(str::to_owned).to_vec(),
            requires: REQUIRES.map(str::to_owned).to_vec(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let _ = ctx.provide_service(SERVICE)?;
            let _ = ctx.provide_service(crate::manifest::UPDATE_SERVICE)?;
            let _ = ctx.subscribe(nacho_boat_client::CONNECTION_CHANGED)?;
            let _ = ctx.subscribe(nacho_contracts::topics::UI_UPDATED)?;
            let _ = ctx.subscribe(api::PROBE_REFRESH_TOPIC)?;
            let host = ContextHost { ctx: ctx.clone() };
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = Some(ctx);
            api::mount(&host).await.map_err(kernel_error)?;
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let ctx = self
                .ctx
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
            if let Some(ctx) = ctx {
                let host = ContextHost { ctx };
                let _ = api::unmount(&host).await;
            }
            Ok(())
        })
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let host = ContextHost {
                ctx: self.context()?,
            };
            api::handle_event(&host, topic, request_json(&data).unwrap_or_default())
                .await
                .map_err(kernel_error)
        })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let ctx = self.context()?;
            let host = ContextHost { ctx };
            let value = request_json(&input)?;
            let work = async {
                let output = api::dispatch(&host, service, method, value)
                    .await
                    .map_err(kernel_error)?;
                Payload::json(&output)
            };
            #[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
            if api::mutates_lifecycle(service, method) {
                let lease_ms = match method {
                    "ensure_endpoint" | "apply" => crate::provision::DEPLOY_TIMEOUT_MS + 30_000,
                    _ => 60_000,
                };
                return self.lifecycle.run(lease_ms, work).await;
            }
            work.await
        })
    }
}

fn request_json(payload: &Payload) -> Result<Value, KernelError> {
    if payload.body.is_empty() {
        return Ok(Value::Null);
    }
    payload.parse_json()
}

fn response_json(payload: &Payload) -> Result<Value, HostError> {
    if payload.body.is_empty() {
        return Ok(Value::Null);
    }
    payload.parse_json().map_err(host_error)
}

fn host_error(error: KernelError) -> HostError {
    match error {
        KernelError::Plugin { code, message } => HostError::new(code, message),
        KernelError::ServiceNotFound(svc) => HostError::new("service_not_found", svc),
        other => HostError::new("kernel", other.to_string()),
    }
}

fn kernel_error(error: HostError) -> KernelError {
    KernelError::plugin(error.code, error.message)
}
