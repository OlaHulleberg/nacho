use std::collections::BTreeSet;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use nacho_contracts::protocol::{
    PluginLoadFileReq, PluginLoadReq, PluginReloadReq, PluginToggleReq, PluginUnloadReq,
};
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::topics;
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use serde_json::json;

const PLUGIN_ID: &str = "nacho.host.kernel-control";
const VERSION: &str = "0.1.0";
const STORAGE_NAMESPACE: &str = "kernel";
const DISABLED_KEY: &str = "disabled_plugins";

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
        emit_ui_updated(&self.kernel).await;
        Payload::json(&json!({ "plugin_id": plugin_id }))
    }

    async fn load_plugin_file(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginLoadFileReq = input.parse_json()?;
        let trimmed = request.path.trim();
        if trimmed.is_empty() {
            return Err(KernelError::plugin("invalid_path", "plugin path is required"));
        }
        let bytes = std::fs::read(trimmed)
            .map_err(|error| KernelError::plugin("read_failed", format!("{trimmed}: {error}")))?;
        let (plugin_id, reloaded) = match self.kernel.load_bytes(&bytes, Payload::empty()).await {
            Ok(id) => (id, false),
            Err(KernelError::AlreadyRegistered(id)) => {
                self.kernel.reload_bytes(&id, &bytes, None).await?;
                (id, true)
            }
            Err(error) => return Err(error),
        };
        set_disabled_flag(&self.kernel, &plugin_id, false).await;
        emit_ui_updated(&self.kernel).await;
        Payload::json(&json!({ "plugin_id": plugin_id, "reloaded": reloaded }))
    }

    async fn reload_plugin(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginReloadReq = input.parse_json()?;
        let bytes = decode_wasm(&request.wasm_base64)?;
        self.kernel
            .reload_bytes(&request.plugin_id, &bytes, None)
            .await?;
        emit_ui_updated(&self.kernel).await;
        Payload::json(&json!({ "reloaded": request.plugin_id }))
    }

    async fn enable_plugin(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginToggleReq = input.parse_json()?;
        self.kernel.enable(&request.plugin_id).await?;
        set_disabled_flag(&self.kernel, &request.plugin_id, false).await;
        emit_ui_updated(&self.kernel).await;
        Payload::json(&json!({ "enabled": request.plugin_id }))
    }

    async fn disable_plugin(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginToggleReq = input.parse_json()?;
        set_disabled_flag(&self.kernel, &request.plugin_id, true).await;
        self.kernel.disable(&request.plugin_id).await?;
        emit_ui_updated(&self.kernel).await;
        Payload::json(&json!({ "disabled": request.plugin_id }))
    }

    async fn unload_plugin(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginUnloadReq = input.parse_json()?;
        set_disabled_flag(&self.kernel, &request.plugin_id, false).await;
        self.kernel.unload(&request.plugin_id).await?;
        emit_ui_updated(&self.kernel).await;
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
                "load_plugin_file" => self.load_plugin_file(input).await,
                "reload_plugin" => self.reload_plugin(input).await,
                "schedule_reload_plugin" => self.schedule_reload_plugin(input).await,
                "enable_plugin" => self.enable_plugin(input).await,
                "disable_plugin" => self.disable_plugin(input).await,
                "unload_plugin" => self.unload_plugin(input).await,
                other => Err(KernelError::plugin(
                    "unknown_method",
                    format!("unsupported method kernel_control.{other}"),
                )),
            }
        })
    }
}

pub(crate) async fn apply_persisted_disabled(kernel: &Kernel) {
    let disabled = load_disabled_set(kernel).await;
    for plugin_id in disabled {
        let _ = kernel.disable(&plugin_id).await;
    }
}

async fn load_disabled_set(kernel: &Kernel) -> BTreeSet<String> {
    let Ok(input) = Payload::json(&KvGetReq {
        namespace: STORAGE_NAMESPACE.to_owned(),
        key: DISABLED_KEY.to_owned(),
    }) else {
        return BTreeSet::new();
    };
    let Ok(output) = kernel.call_service(services::STORAGE, "kv_get", input).await else {
        return BTreeSet::new();
    };
    let Ok(res) = output.parse_json::<KvGetRes>() else {
        return BTreeSet::new();
    };
    res.value
        .and_then(|value| serde_json::from_value::<BTreeSet<String>>(value).ok())
        .unwrap_or_default()
}

async fn set_disabled_flag(kernel: &Kernel, plugin_id: &str, disabled: bool) {
    let mut set = load_disabled_set(kernel).await;
    let changed = if disabled {
        set.insert(plugin_id.to_owned())
    } else {
        set.remove(plugin_id)
    };
    if !changed {
        return;
    }
    let Ok(value) = serde_json::to_value(&set) else {
        return;
    };
    let Ok(input) = Payload::json(&KvPutReq {
        namespace: STORAGE_NAMESPACE.to_owned(),
        key: DISABLED_KEY.to_owned(),
        value,
    }) else {
        return;
    };
    let _ = kernel.call_service(services::STORAGE, "kv_put", input).await;
}

async fn emit_ui_updated(kernel: &Kernel) {
    if let Ok(payload) = Payload::json(&json!({ "kind": "plugins" })) {
        let _ = kernel.emit(topics::UI_UPDATED, payload).await;
    }
}

fn decode_wasm(encoded: &str) -> Result<Vec<u8>, KernelError> {
    STANDARD
        .decode(encoded)
        .map_err(|error| KernelError::plugin("invalid_base64", error.to_string()))
}
