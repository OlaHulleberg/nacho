use crate::host::Live;
use std::sync::Mutex;

use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::Value;

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{AUTO_CHECK_TOPIC, ID, PROVIDES, REQUIRES, UI_SERVICE, VERSION};

pub struct AppUpdaterNativePlugin {
    live: Live,
    ctx: Mutex<Option<Context>>,
}

impl AppUpdaterNativePlugin {
    pub fn new() -> Self {
        Self {
            ctx: Mutex::new(None),
            live: Default::default(),
        }
    }

    fn context(&self) -> Result<Context, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| KernelError::plugin("not_mounted", "app-updater plugin is not mounted"))
    }
}

impl Default for AppUpdaterNativePlugin {
    fn default() -> Self {
        Self::new()
    }
}

struct ContextHost<'a> {
    live: &'a Live,
    ctx: Context,
}

impl Host for ContextHost<'_> {
    fn live(&self) -> &Live {
        self.live
    }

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

impl PluginInstance for AppUpdaterNativePlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(include_str!("../icon.svg"))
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
            let _ = ctx.provide_service(UI_SERVICE)?;
            for topic in [
                AUTO_CHECK_TOPIC,
                crate::manifest::PERIODIC_TOPIC,
                crate::manifest::RETRY_TOPIC,
                crate::manifest::QUEUE_TOPIC,
                nacho_contracts::topics::AGENT_DONE,
            ] {
                let _ = ctx.subscribe(topic)?;
            }
            let _ = ctx.subscribe(nacho_contracts::topics::UPDATES_CHANGED)?;
            let host = ContextHost {
                live: &self.live,
                ctx: ctx.clone(),
            };
            *self.ctx.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctx);
            api::mount(&host).await.map_err(kernel_error)?;
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let ctx = self.ctx.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(ctx) = ctx {
                let host = ContextHost {
                    live: &self.live,
                    ctx,
                };
                let _ = api::unmount(&host).await;
            }
            Ok(())
        })
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        payload: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let ctx = self.context()?;
            let host = ContextHost {
                live: &self.live,
                ctx,
            };
            api::handle_event(&host, topic, payload.parse_json().unwrap_or_default())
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
            let host = ContextHost {
                live: &self.live,
                ctx,
            };
            let input_val = response_json(&input).map_err(kernel_error)?;
            let output = api::dispatch(&host, service, method, input_val)
                .await
                .map_err(kernel_error)?;
            Payload::json(&output)
        })
    }
}

fn response_json(payload: &Payload) -> Result<Value, HostError> {
    if payload.body.is_empty() {
        return Ok(Value::Null);
    }
    payload
        .parse_json()
        .map_err(|error| HostError::new("invalid_json", error.to_string()))
}

fn host_error(error: KernelError) -> HostError {
    match error {
        KernelError::Plugin { code, message } => HostError::new(code, message),
        other => HostError::new("kernel_error", other.to_string()),
    }
}

fn kernel_error(error: HostError) -> KernelError {
    KernelError::plugin(error.code, error.message)
}
