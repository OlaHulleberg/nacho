use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use nacho_contracts::topics;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::Value;

use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, VERSION};
use crate::{activity, api};

pub struct ThreadTitlesNativePlugin {
    ctx: Mutex<Option<Arc<Context>>>,
    epoch: AtomicU64,
}

impl ThreadTitlesNativePlugin {
    pub fn new() -> Self {
        Self {
            ctx: Mutex::new(None),
            epoch: AtomicU64::new(0),
        }
    }

    fn host(&self) -> Result<ContextHost, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .map(ContextHost::new)
            .ok_or_else(|| {
                KernelError::plugin("not_mounted", "thread-titles plugin is not mounted")
            })
    }
}

impl Default for ThreadTitlesNativePlugin {
    fn default() -> Self {
        Self::new()
    }
}

struct ContextHost(Weak<Context>);

impl ContextHost {
    fn new(ctx: &Arc<Context>) -> Self {
        Self(Arc::downgrade(ctx))
    }

    fn context(&self) -> Result<Context, HostError> {
        self.0
            .upgrade()
            .map(|ctx| (*ctx).clone())
            .ok_or_else(|| HostError::new("unmounted", "Thread titles disabled"))
    }
}

impl Host for ContextHost {
    fn cancel(&self, operation: activity::Operation) {
        let host = Self(self.0.clone());
        let cleanup = async move { operation.finish(&host, false).await };
        #[cfg(not(target_arch = "wasm32"))]
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(cleanup);
        }
        #[cfg(target_arch = "wasm32")]
        wasm_bindgen_futures::spawn_local(cleanup);
    }

    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async move {
            let ctx = self.context()?;
            let payload = Payload::json(&input).map_err(host_error)?;
            let response = ctx
                .call_service(service, method, payload)
                .await
                .map_err(host_error)?;
            response_json(&response)
        })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async move {
            let ctx = self.context()?;
            let payload = Payload::json(&data).map_err(host_error)?;
            let _ = ctx.emit(topic, payload).await.map_err(host_error)?;
            Ok(())
        })
    }
}

impl PluginInstance for ThreadTitlesNativePlugin {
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
            for service in PROVIDES {
                ctx.provide_service(service)?;
            }
            ctx.subscribe(topics::SESSION_EVENT)?;
            ctx.subscribe(activity::EXPIRE)?;
            let ctx = Arc::new(ctx);
            let host = ContextHost::new(&ctx);
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = Some(ctx);
            self.epoch
                .store(activity::reset(&host, None).await, Ordering::Release);
            api::mount(&host).await;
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
                let host = ContextHost::new(&ctx);
                activity::reset(&host, Some(self.epoch.load(Ordering::Acquire))).await;
                api::unmount(&host).await;
            }
            Ok(())
        })
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            if topic == activity::EXPIRE
                && let Ok(host) = self.host()
            {
                data.parse_json::<activity::Operation>()?
                    .expire(&host)
                    .await;
            }
            if topic == topics::SESSION_EVENT
                && let Some(trigger) = api::trigger(&data.body)
                && let Ok(host) = self.host()
            {
                let task = async move {
                    let _ = api::automatic(&host, trigger).await;
                };
                #[cfg(not(target_arch = "wasm32"))]
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(task);
                }
                #[cfg(target_arch = "wasm32")]
                wasm_bindgen_futures::spawn_local(task);
            }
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
            let host = self.host()?;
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
    payload
        .parse_json()
        .map_err(|error| HostError::new("invalid_response", error.to_string()))
}

fn host_error(error: KernelError) -> HostError {
    match error {
        KernelError::Plugin { code, message } => HostError::new(code, message),
        other => HostError::new("host_error", other.to_string()),
    }
}

fn kernel_error(error: HostError) -> KernelError {
    KernelError::plugin(error.code, error.message)
}
