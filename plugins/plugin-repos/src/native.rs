use crate::host::Progress;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::Value;

use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, VERSION};
use crate::{api, catalog, store};

pub struct PluginReposNativePlugin {
    live: Progress,
    ctx: Mutex<Option<Context>>,
    reset_on_boot: AtomicBool,
}

impl PluginReposNativePlugin {
    pub fn new() -> Self {
        Self {
            ctx: Mutex::new(None),
            live: Default::default(),
            reset_on_boot: AtomicBool::new(false),
        }
    }

    pub fn for_startup() -> Self {
        Self {
            reset_on_boot: AtomicBool::new(true),
            ..Self::new()
        }
    }

    fn context(&self) -> Result<Context, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| KernelError::plugin("not_mounted", "plugin-repos plugin is not mounted"))
    }
}

impl Default for PluginReposNativePlugin {
    fn default() -> Self {
        Self::new()
    }
}

pub async fn read_official_index(ctx: &Context) -> Result<Value, KernelError> {
    let host = ContextHost {
        live: &Progress::default(),
        ctx: ctx.clone(),
    };
    catalog::read_official_index(&host)
        .await
        .map_err(kernel_error)
}

struct ContextHost<'a> {
    live: &'a Progress,
    ctx: Context,
}

impl Host for ContextHost<'_> {
    fn live(&self) -> &Progress {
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

impl PluginInstance for PluginReposNativePlugin {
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
            let _ = ctx.provide_service(services::PLUGIN_REPOS)?;
            if self.reset_on_boot.swap(false, Ordering::Relaxed) {
                store::reset_updates(&ContextHost {
                    live: &self.live,
                    ctx: ctx.clone(),
                })
                .await;
            }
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
            let host = ContextHost {
                live: &self.live,
                ctx,
            };
            let value = request_json(&input)?;
            let output = api::dispatch(&host, service, method, value)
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
