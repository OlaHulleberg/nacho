use std::sync::{Arc, Mutex};

use nacho_kernel::{BoxFuture, Caller, Context, KernelError, Manifest, NativeInvoke, NativeValue, Payload, PluginInstance};
use serde_json::Value;

use crate::api;
use crate::render::{self, LoadMode};
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REFRESH_TOPIC, REQUIRES, SERVICE, VERSION};

pub struct WorkbenchNativePlugin {
    ctx: Mutex<Option<Context>>,
}

impl WorkbenchNativePlugin {
    pub fn new() -> Self {
        Self {
            ctx: Mutex::new(None),
        }
    }

    fn context(&self) -> Result<Context, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| KernelError::plugin("not_mounted", "ui-workbench plugin is not mounted"))
    }
}

impl Default for WorkbenchNativePlugin {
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

impl PluginInstance for WorkbenchNativePlugin {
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
            let _ = ctx.provide_service(SERVICE)?;
            let _ = ctx.subscribe(REFRESH_TOPIC)?;
            let host = ContextHost { ctx: ctx.clone() };
            api::mount(&host, true).await.map_err(kernel_error)?;
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = Some(ctx);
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

    fn invoke_native<'a>(
        &'a self,
        _caller: &'a Caller,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> NativeInvoke<'a> {
        if service != SERVICE || method != "render_ui" {
            return NativeInvoke::Unsupported(input);
        }
        NativeInvoke::Pending(Box::pin(async move {
            let ctx = self.context()?;
            let host = ContextHost { ctx };
            let value = request_json(&input)?;
            let mode = if value["force"] == true
                || value["refresh"] == true
                || value["force_refresh"] == true
            {
                LoadMode::Force
            } else {
                LoadMode::Swr
            };
            let client_context = crate::host::decode(value["client_context"].clone())
                .map_err(kernel_error)?;
            let surface = render::render_surface(&host, mode, client_context)
                .await
                .map_err(kernel_error)?;
            Ok(Arc::new(surface) as NativeValue)
        }))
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
            let output = api::dispatch(&host, service, method, value)
                .await
                .map_err(kernel_error)?;
            Payload::json(&output)
        })
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        let topic = topic.to_owned();
        Box::pin(async move {
            let ctx = self.context()?;
            let host = ContextHost { ctx };
            let value = request_json(&data)?;
            api::handle_event(&host, &topic, value)
                .await
                .map_err(kernel_error)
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
    HostError::new("kernel", error.to_string())
}

fn kernel_error(error: HostError) -> KernelError {
    KernelError::plugin(error.code, error.message)
}
