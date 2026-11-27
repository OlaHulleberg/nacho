use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use nacho_contracts::protocol::{PluginLoadReq, PluginReloadReq, PluginUnloadReq};
use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use serde_json::json;

const PLUGIN_ID: &str = "nacho.host.kernel-control";
const VERSION: &str = "0.1.0";

pub struct KernelControlPlugin {
    kernel: Kernel,
}

impl KernelControlPlugin {
    pub fn new(kernel: Kernel) -> Self {
        Self { kernel }
    }

    async fn load_plugin(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginLoadReq = input.parse_json()?;
        let bytes = decode_wasm(&request.wasm_base64)?;
        let plugin_id = self.kernel.load_bytes(&bytes, Payload::empty()).await?;
        Payload::json(&json!({ "plugin_id": plugin_id }))
    }

    async fn reload_plugin(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginReloadReq = input.parse_json()?;
        let bytes = decode_wasm(&request.wasm_base64)?;
        self.kernel
            .reload_bytes(&request.plugin_id, &bytes, None)
            .await?;
        Payload::json(&json!({ "reloaded": request.plugin_id }))
    }

    async fn unload_plugin(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginUnloadReq = input.parse_json()?;
        self.kernel.unload(&request.plugin_id).await?;
        Payload::json(&json!({ "unloaded": request.plugin_id }))
    }

    async fn schedule_reload_plugin(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginReloadReq = input.parse_json()?;
        let bytes = decode_wasm(&request.wasm_base64)?;
        let plugin_id = request.plugin_id;
        let target = plugin_id.clone();
        let kernel = self.kernel.clone();
        std::mem::drop(tokio::spawn(async move {
            tokio::task::yield_now().await;
            if let Err(error) = kernel.reload_bytes(&target, &bytes, None).await {
                tracing::warn!(plugin = %target, error = %error, "scheduled plugin reload failed");
            }
        }));
        Payload::json(&json!({ "scheduled": true, "plugin_id": plugin_id }))
    }
}

impl PluginInstance for KernelControlPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: VERSION.to_owned(),
            provides: vec![services::KERNEL_CONTROL.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::KERNEL_CONTROL)?;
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
            if service != services::KERNEL_CONTROL {
                return Err(KernelError::plugin(
                    "unknown_service",
                    format!("unsupported service {service}"),
                ));
            }
            match method {
                "status" => Payload::json(&self.kernel.status()),
                "load_plugin" => self.load_plugin(input).await,
                "reload_plugin" => self.reload_plugin(input).await,
                "schedule_reload_plugin" => self.schedule_reload_plugin(input).await,
                "unload_plugin" => self.unload_plugin(input).await,
                other => Err(KernelError::plugin(
                    "unknown_method",
                    format!("unsupported method kernel_control.{other}"),
                )),
            }
        })
    }
}

fn decode_wasm(encoded: &str) -> Result<Vec<u8>, KernelError> {
    STANDARD
        .decode(encoded)
        .map_err(|error| KernelError::plugin("invalid_base64", error.to_string()))
}
