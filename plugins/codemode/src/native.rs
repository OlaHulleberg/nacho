use std::sync::Mutex;

use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::Value;

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, VERSION};

pub struct CodeModeNativePlugin {
    ctx: Mutex<Option<Context>>,
    defer_workspace: bool,
}

impl CodeModeNativePlugin {
    pub fn new() -> Self {
        Self::with_deferred_workspace(false)
    }

    pub fn new_deferred() -> Self {
        Self::with_deferred_workspace(true)
    }

    fn with_deferred_workspace(defer_workspace: bool) -> Self {
        Self {
            ctx: Mutex::new(None),
            defer_workspace,
        }
    }

    fn context(&self) -> Result<Context, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| KernelError::plugin("not_mounted", "codemode plugin is not mounted"))
    }
}

impl Default for CodeModeNativePlugin {
    fn default() -> Self {
        Self::new()
    }
}

struct ContextHost {
    ctx: Context,
}

impl Host for ContextHost {
    fn javascript<'a>(
        &'a self,
        request: &'a nacho_contracts::exec::ExecRequest,
        bindings: Value,
    ) -> HostFuture<'a, Result<nacho_contracts::exec::ExecResult, HostError>> {
        Box::pin(async move {
            let run = crate::javascript::Program::new(request, bindings);
            let bridge = crate::javascript::Bridge::new(self.ctx.clone(), &run);
            bridge.check().await.map_err(host_error)?;
            #[cfg(not(target_arch = "wasm32"))]
            let result = crate::javascript::local::run(run, bridge.clone())
                .await
                .map_err(host_error)?;
            #[cfg(target_arch = "wasm32")]
            let result = crate::host::call_json(self, services::EXEC, "javascript", &run).await?;
            bridge.authorize_commit(&result).await.map_err(host_error)?;
            Ok(result)
        })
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
}

impl PluginInstance for CodeModeNativePlugin {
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
            let _ = ctx.provide_service(services::WORKSPACE)?;
            let _ = ctx.provide_service(services::CODEMODE)?;
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = Some(ctx);
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = None;
            Ok(())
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
            let output = if self.defer_workspace {
                api::dispatch_with(&host, service, method, value, true).await
            } else {
                api::dispatch(&host, service, method, value).await
            }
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
    HostError::new("kernel", error.to_string())
}

fn kernel_error(error: HostError) -> KernelError {
    KernelError::plugin(error.code, error.message)
}
