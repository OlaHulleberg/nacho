use std::collections::BTreeSet;
use std::sync::Arc;

use futures_util::lock::Mutex;
use nacho_contracts::protocol::{PluginToggleReq, PluginUnloadReq};
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::{CONTRACTS_VERSION, services};
use nacho_kernel::{
    BoxFuture, Caller, Context, Kernel, KernelError, Manifest, Payload, PluginInstance,
};
use serde_json::json;

use crate::plugin_store::{DynamicPlugins, emit_updated};

mod install;

const PLUGIN_ID: &str = "nacho.host.kernel-control";
const VERSION: &str = "0.1.0";
const STORAGE_NAMESPACE: &str = "kernel";
const DISABLED_KEY: &str = "disabled_plugins";

pub struct CfKernelControlPlugin {
    kernel: Kernel,
    plugins: Arc<DynamicPlugins>,
    mutation: Mutex<()>,
}

impl CfKernelControlPlugin {
    pub(crate) fn new(kernel: Kernel, plugins: Arc<DynamicPlugins>) -> Self {
        Self {
            kernel,
            plugins,
            mutation: Mutex::new(()),
        }
    }

    fn status(&self) -> Result<Payload, KernelError> {
        let mut value = serde_json::to_value(self.kernel.status())
            .map_err(|error| KernelError::plugin("encode", error.to_string()))?;
        value["contracts_version"] = json!(CONTRACTS_VERSION);
        Payload::json(&value)
    }

    async fn enable_plugin(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginToggleReq = input.parse_json()?;
        if let Some(record) = self.record(&request.plugin_id).await? {
            self.toggle(record, true).await?;
        } else {
            self.kernel.enable(&request.plugin_id).await?;
            set_disabled_flag(&self.kernel, &request.plugin_id, false).await;
            emit_updated(&self.kernel).await;
        }
        Payload::json(&json!({ "enabled": request.plugin_id }))
    }

    async fn disable_plugin(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginToggleReq = input.parse_json()?;
        if let Some(record) = self.record(&request.plugin_id).await? {
            self.toggle(record, false).await?;
        } else {
            set_disabled_flag(&self.kernel, &request.plugin_id, true).await;
            self.kernel.disable(&request.plugin_id).await?;
            emit_updated(&self.kernel).await;
        }
        Payload::json(&json!({ "disabled": request.plugin_id }))
    }

    async fn unload_plugin(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: PluginUnloadReq = input.parse_json()?;
        if let Some(record) = self.record(&request.plugin_id).await? {
            self.remove(record).await?;
        } else {
            set_disabled_flag(&self.kernel, &request.plugin_id, false).await;
            self.kernel.unload(&request.plugin_id).await?;
            emit_updated(&self.kernel).await;
        }
        Payload::json(&json!({ "unloaded": request.plugin_id }))
    }

    async fn mutate(
        &self,
        caller: &Caller,
        method: &str,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let Some(_guard) = self.mutation.try_lock() else {
            return Err(KernelError::plugin(
                "busy",
                "Another plugin change is in progress",
            ));
        };
        match method {
            "load_plugin" => self.load_plugin(caller, input).await,
            "reload_plugin" => self.reload_plugin(caller, input).await,
            "install_batch" => self.install_batch(caller, input).await,
            "enable_plugin" => self.enable_plugin(input).await,
            "disable_plugin" => self.disable_plugin(input).await,
            "unload_plugin" => self.unload_plugin(input).await,
            other => Err(KernelError::plugin(
                "unknown_method",
                format!("unsupported method kernel_control.{other}"),
            )),
        }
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

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a Caller,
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
                "status" => self.status(),
                "list_persisted" => self.list_persisted().await,
                method => self.mutate(caller, method, input).await,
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
