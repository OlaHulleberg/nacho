use std::sync::Mutex;

use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::Value;

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, VERSION};

pub trait ChannelRouter: Send + Sync {
    fn route<'a>(
        &'a self,
        method: &'a str,
        input: Value,
    ) -> BoxFuture<'a, Result<Value, KernelError>>;
    fn now_ms(&self) -> u64;
}
type Router = Option<std::sync::Arc<dyn ChannelRouter>>;
pub struct ChannelsNativePlugin {
    router: Router,
    hub: bool,
    ctx: Mutex<Option<Context>>,
}

impl ChannelsNativePlugin {
    pub fn new() -> Self {
        Self {
            ctx: Mutex::new(None),
            router: None,
            hub: false,
        }
    }

    pub fn routed(router: std::sync::Arc<dyn ChannelRouter>, hub: bool) -> Self {
        Self {
            router: Some(router),
            hub,
            ..Self::new()
        }
    }
    fn host(&self, ctx: Context) -> ContextHost {
        ContextHost {
            ctx,
            router: self.router.clone(),
            hub: self.hub,
        }
    }
    fn context(&self) -> Result<Context, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| KernelError::plugin("not_mounted", "channels plugin is not mounted"))
    }
}

impl Default for ChannelsNativePlugin {
    fn default() -> Self {
        Self::new()
    }
}

struct ContextHost {
    router: Router,
    hub: bool,
    ctx: Context,
}

impl Host for ContextHost {
    fn now(&self) -> u64 {
        self.router
            .as_ref()
            .map_or_else(crate::host::clock, |r| r.now_ms())
    }
    fn proxy(&self) -> bool {
        self.router.is_some() && !self.hub
    }
    fn hub(&self) -> bool {
        self.hub
    }
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            if service == "channel_router"
                && let Some(router) = &self.router
            {
                return router.route(method, input).await.map_err(host_error);
            }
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

impl PluginInstance for ChannelsNativePlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(include_str!("../icon.svg"))
    }

    fn describe(&self) -> Manifest {
        Manifest {
            id: ID.to_owned(),
            version: VERSION.to_owned(),
            provides: PROVIDES.map(str::to_owned).to_vec(),
            requires: if self.hub {
                vec![nacho_contracts::services::STORAGE.into()]
            } else {
                REQUIRES.map(str::to_owned).to_vec()
            },
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let _ = ctx.provide_service(PROVIDES[0])?;

            api::mount(&self.host(ctx.clone()))
                .await
                .map_err(kernel_error)?;
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = Some(ctx);
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            if let Ok(ctx) = self.context() {
                let _ = self
                    .host(ctx)
                    .call(
                        nacho_contracts::services::TOOLS,
                        "unregister_plugin",
                        serde_json::json!({"plugin_id":ID}),
                    )
                    .await;
            }
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = None;
            Ok(())
        })
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a nacho_kernel::Caller,
        _service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let ctx = self.context()?;
            let host = self.host(ctx);
            let value = request_json(&input)?;
            let output = api::dispatch(&host, caller.plugin_id(), method, value)
                .await
                .map_err(kernel_error)?;
            Payload::json(&output)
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
        other => HostError::new("kernel", other.to_string()),
    }
}

fn kernel_error(error: HostError) -> KernelError {
    KernelError::plugin(error.code, error.message)
}
