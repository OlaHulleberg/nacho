use std::sync::Mutex;

use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::Value;

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, VERSION};

pub struct GithubNativePlugin {
    webhook_secret: crate::webhook::Lookup,
    ctx: Mutex<Option<Context>>,
    cloud: bool,
}

impl GithubNativePlugin {
    pub fn new() -> Self {
        Self::with_cloud(false)
    }

    pub fn cloud() -> Self {
        Self::with_cloud(true)
    }

    pub fn with_cloud(cloud: bool) -> Self {
        Self {
            ctx: Mutex::new(None),
            cloud,
            webhook_secret: Box::new(|name| std::env::var(name).ok()),
        }
    }

    pub fn with_webhook_secrets(
        mut self,
        lookup: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        self.webhook_secret = Box::new(lookup);
        self
    }

    fn context(&self) -> Result<Context, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| KernelError::plugin("not_mounted", "github plugin is not mounted"))
    }
}

impl Default for GithubNativePlugin {
    fn default() -> Self {
        Self::new()
    }
}

struct ContextHost {
    ctx: Context,
    cloud: bool,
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

    fn cloud(&self) -> bool {
        self.cloud
    }
}

impl PluginInstance for GithubNativePlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(crate::manifest::ICON_SVG)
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
            let _ = ctx.provide_service(services::GITHUB)?;
            let _ = ctx.subscribe(nacho_contracts::topics::AGENT_CANCEL_REQUESTED)?;
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = Some(ctx.clone());
            let host = ContextHost {
                ctx,
                cloud: self.cloud,
            };
            api::mount(&host).await.map_err(kernel_error)?;
            Ok(())
        })
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let Ok(ctx) = self.context() else {
                return Ok(());
            };
            let value = response_json(&data).map_err(kernel_error)?;
            let host = ContextHost {
                ctx,
                cloud: self.cloud,
            };
            api::on_event(&host, topic, value)
                .await
                .map_err(kernel_error)
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            if let Ok(ctx) = self.context() {
                let host = ContextHost {
                    ctx,
                    cloud: self.cloud,
                };
                let _ = api::unmount(&host).await;
            }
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
        self.invoke_service_with_caller(
            &nacho_kernel::Caller::Host,
            service,
            method,
            input,
        )
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a nacho_kernel::Caller,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            let ctx = self.context()?;
            let host = ContextHost {
                ctx,
                cloud: self.cloud,
            };
            if service == services::GITHUB && method == "verify_webhook" {
                return crate::webhook::verify(input, &self.webhook_secret);
            }
            let value = request_json(&input)?;
            let output =
                api::dispatch_with_caller(&host, caller.plugin_id(), service, method, value)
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
