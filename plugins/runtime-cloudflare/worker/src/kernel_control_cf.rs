use std::collections::BTreeSet;

use nacho_contracts::protocol::{PersistedPluginsRes, PluginToggleReq, PluginUnloadReq};
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::{CONTRACTS_VERSION, services, topics};
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use serde_json::json;

const PLUGIN_ID: &str = "nacho.host.kernel-control";
const VERSION: &str = "0.1.0";
const STORAGE_NAMESPACE: &str = "kernel";
const DISABLED_KEY: &str = "disabled_plugins";

pub struct CfKernelControlPlugin {
    kernel: Kernel,
}

impl CfKernelControlPlugin {
    pub fn new(kernel: Kernel) -> Self {
        Self { kernel }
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
}

impl PluginInstance for CfKernelControlPlugin {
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
                "status" => {
                    let mut value = serde_json::to_value(self.kernel.status())
                        .map_err(|error| KernelError::plugin("encode", error.to_string()))?;
                    if let Some(map) = value.as_object_mut() {
                        map.insert(
                            "contracts_version".to_owned(),
                            serde_json::Value::String(CONTRACTS_VERSION.to_owned()),
                        );
                    }
                    Payload::json(&value)
                }
                "list_persisted" => Payload::json(&PersistedPluginsRes {
                    contracts_version: CONTRACTS_VERSION.to_owned(),
                    plugins: Vec::new(),
                }),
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
