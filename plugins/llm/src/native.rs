use std::sync::{Mutex, MutexGuard};

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};

use crate::api;
use crate::fault::Fault;
use crate::transport::Transport;

pub struct NativeTransport<'a> {
    ctx: &'a Context,
}

impl<'a> NativeTransport<'a> {
    pub fn new(ctx: &'a Context) -> Self {
        Self { ctx }
    }
}

impl Transport for NativeTransport<'_> {
    async fn request(&self, request: &HttpRequest) -> Result<HttpResponse, Fault> {
        let input = Payload::json(request)?;
        let output = self
            .ctx
            .call_service(services::HTTP, "request", input)
            .await?;
        Ok(output.parse_json()?)
    }

    async fn call(
        &self,
        service: &str,
        method: &str,
        input: &serde_json::Value,
    ) -> Result<serde_json::Value, Fault> {
        let payload = Payload::json(input)?;
        let output = self.ctx.call_service(service, method, payload).await?;
        if output.body.is_empty() {
            return Ok(serde_json::Value::Null);
        }
        Ok(output.parse_json()?)
    }
}

pub struct LlmNativePlugin {
    context: Mutex<Option<Context>>,
}

impl LlmNativePlugin {
    pub fn new() -> Self {
        Self {
            context: Mutex::new(None),
        }
    }

    fn recovered(&self) -> MutexGuard<'_, Option<Context>> {
        self.context
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn mounted(&self) -> Result<Context, KernelError> {
        self.recovered()
            .clone()
            .ok_or_else(|| KernelError::plugin("not_mounted", "llm native plugin is not mounted"))
    }
}

impl Default for LlmNativePlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginInstance for LlmNativePlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(include_str!("../icon.svg"))
    }

    fn describe(&self) -> Manifest {
        crate::kernel_manifest()
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::LLM)?;
            *self.recovered() = Some(ctx);
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            self.recovered().take();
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
            if service != services::LLM {
                return Err(KernelError::plugin(
                    "unknown_service",
                    format!("unsupported service {service}"),
                ));
            }
            let context = self.mounted()?;
            let transport = NativeTransport::new(&context);
            let output = api::handle(&transport, method, &input.body).await?;
            Payload::json(&output)
        })
    }
}