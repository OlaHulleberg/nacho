use std::sync::{Arc, Mutex, OnceLock};

use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::Value;

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, TICK_TOPIC, VERSION};

pub struct AutomationsNativePlugin {
    permissions_only: bool,
    ctx: Mutex<Option<Context>>,
    origin: Arc<OnceLock<String>>,
}

impl AutomationsNativePlugin {
    pub fn new() -> Self {
        Self {
            ctx: Mutex::new(None),
            permissions_only: false,
            origin: Arc::default(),
        }
    }

    pub fn permissions_only() -> Self {
        Self {
            permissions_only: true,
            ..Self::new()
        }
    }
    pub fn with_origin(mut self, origin: Arc<OnceLock<String>>) -> Self {
        self.origin = origin;
        self
    }

    pub async fn receive_verified(&self, req: crate::webhook::Request) -> u16 {
        let Ok(ctx) = self.context() else { return 503 };
        crate::listener::receive(&self.host(ctx), req)
            .await
            .unwrap_or(503)
    }

    fn host(&self, ctx: Context) -> ContextHost {
        ContextHost {
            ctx,
            origin: self.origin.clone(),
        }
    }

    fn context(&self) -> Result<Context, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| KernelError::plugin("not_mounted", "automations plugin is not mounted"))
    }
}

impl Default for AutomationsNativePlugin {
    fn default() -> Self {
        Self::new()
    }
}

struct ContextHost {
    ctx: Context,
    origin: Arc<OnceLock<String>>,
}

impl Host for ContextHost {
    fn public_origin(&self) -> &str {
        self.origin.get().map_or("", String::as_str)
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

    fn now_ms(&self) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_millis() as u64)
                .unwrap_or(0)
        }
        #[cfg(target_arch = "wasm32")]
        {
            js_sys::Date::now() as u64
        }
    }
}

impl PluginInstance for AutomationsNativePlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(include_str!("../icon.svg"))
    }

    fn describe(&self) -> Manifest {
        Manifest {
            id: ID.to_owned(),
            version: VERSION.to_owned(),
            provides: if self.permissions_only {
                vec![]
            } else {
                PROVIDES.map(str::to_owned).to_vec()
            },
            requires: if self.permissions_only {
                vec![services::PERMISSIONS.into()]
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
            if self.permissions_only {
                crate::tools::register_permission(&self.host(ctx)).await;
                return Ok(());
            }
            let _ = ctx.provide_service(services::AUTOMATIONS)?;
            ctx.subscribe(TICK_TOPIC)?;
            ctx.subscribe(crate::listener::TOPIC)?;
            ctx.subscribe(crate::listener::POLL)?;
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = Some(ctx.clone());
            let host = self.host(ctx);
            api::mount(&host).await.map_err(kernel_error)?;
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
                let host = self.host(ctx);
                let _ = api::unmount(&host).await;
            }
            Ok(())
        })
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
            let host = self.host(ctx);
            let value = request_json(&input)?;
            if service == services::AUTOMATIONS && method == "resolve_timer" {
                if caller.plugin_id() != Some("nacho.decisions") {
                    return Err(KernelError::plugin("forbidden_caller", "Decision required"));
                }
                let output = crate::timer::resolve(&host, value)
                    .await
                    .map_err(kernel_error)?;
                return Payload::json(&output);
            }
            if service == services::AUTOMATIONS && method == "apply_listener" {
                if caller.plugin_id() != Some("nacho.github") {
                    return Err(KernelError::plugin(
                        "forbidden_caller",
                        "GitHub approval required",
                    ));
                }
                let output = crate::listener::apply(&host, value)
                    .await
                    .map_err(kernel_error)?;
                return Payload::json(&output);
            }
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
        Box::pin(async move {
            let Ok(ctx) = self.context() else {
                return Ok(());
            };
            let host = self.host(ctx);
            if topic == crate::listener::POLL {
                let payload = request_json(&data)?;
                if let Some(id) = payload["id"].as_str() {
                    crate::listener::poll(&host, id)
                        .await
                        .map_err(kernel_error)?;
                }
            } else if topic == crate::listener::TOPIC {
                let payload = request_json(&data)?;
                if let Some(id) = payload["id"].as_str() {
                    crate::listener::tick(&host, id)
                        .await
                        .map_err(kernel_error)?;
                }
            } else if topic == TICK_TOPIC {
                api::tick(&host).await;
            }
            Ok(())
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
    let code = match error {
        KernelError::Plugin { code, message } => return HostError::new(code, message),
        KernelError::ServiceNotFound(_) => "service_not_found",
        _ => "kernel",
    };
    HostError::new(code, error.to_string())
}

fn kernel_error(error: HostError) -> KernelError {
    KernelError::plugin(error.code, error.message)
}
