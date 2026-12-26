use std::sync::{Arc, Mutex};

use nacho_contracts::{services, topics};
use nacho_kernel::{
    BoxFuture, Context, InterceptOutcome, KernelError, Manifest, Payload, PluginInstance,
};
use serde_json::Value;

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{
    AUTO_VERSION_CHECK_TOPIC, CLEAR_UPDATE_NOTICE_TOPIC, ID, PROVIDES, REFRESH_CLOUD_LIST_TOPIC,
    REQUIRES, SYNC_STALE_STATUS_TOPIC, UI_SERVICE, VERSION,
};

pub struct AcpRemoteNativePlugin {
    ctx: Mutex<Option<Context>>,
    update_busy: Arc<Mutex<bool>>,
}

impl AcpRemoteNativePlugin {
    pub fn new() -> Self {
        Self {
            ctx: Mutex::new(None),
            update_busy: Arc::new(Mutex::new(false)),
        }
    }

    fn context(&self) -> Result<Context, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| KernelError::plugin("not_mounted", "acp-remote plugin is not mounted"))
    }
}

impl Default for AcpRemoteNativePlugin {
    fn default() -> Self {
        Self::new()
    }
}

struct ContextHost {
    ctx: Context,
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
}

#[cfg(not(target_arch = "wasm32"))]
fn dispatch_cancel(ctx: Context, value: Value) {
    let task = nacho_kernel::dispatch::in_plugin_scope(ID, async move {
        api::forward_cancel(&ContextHost { ctx }, value).await;
    });
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn(task);
    } else {
        let _ = std::thread::Builder::new().spawn(move || {
            if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                runtime.block_on(task);
            }
        });
    }
}

#[cfg(target_arch = "wasm32")]
fn dispatch_cancel(ctx: Context, value: Value) {
    wasm_bindgen_futures::spawn_local(async move {
        api::forward_cancel(&ContextHost { ctx }, value).await;
    });
}

impl PluginInstance for AcpRemoteNativePlugin {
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
            let _ = ctx.provide_service(services::ACP_REMOTE)?;
            let _ = ctx.provide_service(UI_SERVICE)?;
            let _ = ctx.provide_service(crate::manifest::UPDATE_SERVICE)?;
            let _ = ctx.intercept(topics::AGENT_PRE_TURN, 100)?;
            let _ = ctx.subscribe(AUTO_VERSION_CHECK_TOPIC)?;
            let _ = ctx.subscribe(CLEAR_UPDATE_NOTICE_TOPIC)?;
            let _ = ctx.subscribe(REFRESH_CLOUD_LIST_TOPIC)?;
            let _ = ctx.subscribe(SYNC_STALE_STATUS_TOPIC)?;
            let _ = ctx.subscribe(topics::UI_UPDATED)?;
            let _ = ctx.intercept(topics::AGENT_CANCEL_REQUESTED, 100)?;
            let host = ContextHost { ctx: ctx.clone() };
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = Some(ctx);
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
                let host = ContextHost { ctx };
                let _ = api::unmount(&host).await;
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
            let ctx = self.context()?;
            let host = ContextHost { ctx };
            let value = request_json(&input)?;
            let _guard = if update_operation(service, method, &value) {
                Some(UpdateBusyGuard::acquire(&self.update_busy)?)
            } else {
                None
            };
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
        let topic = topic.to_owned();
        Box::pin(async move {
            let ctx = self.context()?;
            let host = ContextHost { ctx };
            let value = request_json(&data)?;
            api::handle_event(&host, &topic, value)
                .await
                .map_err(kernel_error)
        })
    }

    fn on_intercept<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<InterceptOutcome, KernelError>> {
        let topic = topic.to_owned();
        Box::pin(async move {
            if topic == topics::AGENT_CANCEL_REQUESTED
                && let (Ok(ctx), Ok(value)) = (self.context(), request_json(&data))
            {
                dispatch_cancel(ctx, value);
            }
            if topic != topics::AGENT_PRE_TURN {
                return Ok(InterceptOutcome::Pass(data));
            }
            let value = request_json(&data)?;
            let updated = api::intercept_pre_turn(value).map_err(kernel_error)?;
            Ok(InterceptOutcome::Pass(Payload::json(&updated)?))
        })
    }
}

struct UpdateBusyGuard {
    busy: Arc<Mutex<bool>>,
}

impl UpdateBusyGuard {
    fn acquire(busy: &Arc<Mutex<bool>>) -> Result<Self, KernelError> {
        let mut held = busy.lock().unwrap_or_else(|error| error.into_inner());
        if *held {
            return Err(KernelError::plugin(
                "acp_update_busy",
                "Harness update already in progress.",
            ));
        }
        *held = true;
        Ok(Self {
            busy: Arc::clone(busy),
        })
    }
}

impl Drop for UpdateBusyGuard {
    fn drop(&mut self) {
        let mut held = self
            .busy
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *held = false;
    }
}

fn update_operation(service: &str, method: &str, input: &Value) -> bool {
    if service == crate::manifest::UPDATE_SERVICE {
        return method == "apply";
    }
    if service == services::ACP_REMOTE {
        return matches!(method, "update_harness" | "update_all_harnesses");
    }
    service == crate::manifest::UI_SERVICE
        && method == "ui_action"
        && matches!(
            input["action_id"].as_str(),
            Some("update_harness" | "update_all_harnesses")
        )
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
        KernelError::ServiceNotFound(svc) => HostError::new("service_not_found", svc),
        other => HostError::new("kernel", other.to_string()),
    }
}

fn kernel_error(error: HostError) -> KernelError {
    KernelError::plugin(error.code, error.message)
}
