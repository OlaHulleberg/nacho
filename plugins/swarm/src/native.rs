use std::sync::{Arc, Mutex};

use nacho_contracts::{services, topics};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::Value;

use crate::api;
use crate::board;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, VERSION};

type Spawner = Arc<dyn Fn(BoxFuture<'static, ()>) + Send + Sync>;

pub struct SwarmNativePlugin {
    ctx: Mutex<Option<Context>>,
    spawner: Option<Spawner>,
}

impl SwarmNativePlugin {
    pub fn new() -> Self {
        Self {
            ctx: Mutex::new(None),
            spawner: None,
        }
    }

    pub fn with_spawner(spawn: impl Fn(BoxFuture<'static, ()>) + Send + Sync + 'static) -> Self {
        Self {
            spawner: Some(Arc::new(spawn)),
            ..Self::new()
        }
    }

    fn host(&self, ctx: Context) -> ContextHost {
        ContextHost {
            ctx,
            spawner: self.spawner.clone(),
        }
    }

    fn context(&self) -> Result<Context, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| KernelError::plugin("not_mounted", "swarm plugin is not mounted"))
    }
}

impl Default for SwarmNativePlugin {
    fn default() -> Self {
        Self::new()
    }
}

struct ContextHost {
    ctx: Context,
    spawner: Option<Spawner>,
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

    fn can_spawn(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if tokio::runtime::Handle::try_current().is_ok() {
            return true;
        }
        self.spawner.is_some()
    }

    fn spawn_call(&self, service: String, method: String, input: Value) -> bool {
        let Ok(payload) = Payload::json(&input) else {
            return false;
        };
        let ctx = self.ctx.clone();
        let future = Box::pin(async move {
            let _ = ctx.call_service(&service, &method, payload).await;
        });
        if let Some(spawn) = &self.spawner {
            spawn(future);
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(future);
            return true;
        }
        false
    }
}

impl PluginInstance for SwarmNativePlugin {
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
            let _ = ctx.provide_service(services::SWARM)?;
            let _ = ctx.subscribe(topics::AGENT_DONE)?;
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = Some(ctx.clone());
            let host = self.host(ctx);
            api::mount(&host).await.map_err(kernel_error)?;
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            if let Ok(ctx) = self.context() {
                let host = self.host(ctx);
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
        Box::pin(async move {
            let ctx = self.context()?;
            let host = self.host(ctx);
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
        let ctx = self.context();
        Box::pin(async move {
            if topic != topics::AGENT_DONE {
                return Ok(());
            }
            let Ok(ctx) = ctx else {
                return Ok(());
            };
            let Ok(value) = request_json(&data) else {
                return Ok(());
            };
            let Some(session_id) = value.get("session_id").and_then(Value::as_str) else {
                return Ok(());
            };
            let host = self.host(ctx);
            let _ = board::on_session_done(&host, session_id).await;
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
    HostError::new("kernel", error.to_string())
}

fn kernel_error(error: HostError) -> KernelError {
    KernelError::plugin(error.code, error.message)
}
