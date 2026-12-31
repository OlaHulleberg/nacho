use std::sync::{Arc, Mutex};

use nacho_contracts::session::{ListSessionsRes, SessionMeta};
use nacho_contracts::ui::UiNode;
use nacho_kernel::{
    BoxFuture, Caller, Context, KernelError, Manifest, NativeInvoke, Payload, PluginInstance,
    ServiceOutput,
};
use serde_json::Value;

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, SERVICE, VERSION};
use crate::render;

pub struct SidebarNativePlugin {
    ctx: Mutex<Option<Context>>,
}

impl SidebarNativePlugin {
    pub fn new() -> Self {
        Self {
            ctx: Mutex::new(None),
        }
    }

    fn context(&self) -> Result<Context, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| KernelError::plugin("not_mounted", "ui-sidebar plugin is not mounted"))
    }
}

impl Default for SidebarNativePlugin {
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

    fn call_bytes<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Vec<u8>,
    ) -> HostFuture<'a, Result<Vec<u8>, HostError>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            let payload = Payload {
                content_type: "application/json".to_owned(),
                body: input,
            };
            let response = ctx
                .call_service(service, method, payload)
                .await
                .map_err(host_error)?;
            Ok(response.body)
        })
    }

    fn call_slot<'a>(
        &'a self,
        input: Vec<u8>,
    ) -> HostFuture<'a, Result<Vec<UiNode>, HostError>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            let payload = Payload {
                content_type: "application/json".to_owned(),
                body: input,
            };
            match ctx
                .call_service_native("service.ui.shell", "render_slot", payload)
                .await
                .map_err(host_error)?
            {
                ServiceOutput::Native(val) => match val.downcast::<Vec<UiNode>>() {
                    Ok(arc) => Ok(Arc::try_unwrap(arc).unwrap_or_else(|a| (*a).clone())),
                    Err(_) => Err(HostError::new("deserialize", "unexpected native slot type")),
                },
                ServiceOutput::Payload(resp) => {
                    #[derive(serde::Deserialize)]
                    struct SlotRes {
                        #[serde(default)]
                        nodes: Vec<UiNode>,
                    }
                    if resp.body.is_empty() {
                        Ok(Vec::new())
                    } else {
                        let parsed: SlotRes = serde_json::from_slice(&resp.body)
                            .map_err(|error| HostError::new("deserialize", error.to_string()))?;
                        Ok(parsed.nodes)
                    }
                }
            }
        })
    }

    fn call_list_sessions<'a>(&'a self) -> HostFuture<'a, Result<Vec<SessionMeta>, HostError>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            match ctx
                .call_service_native(
                    nacho_contracts::services::SESSION,
                    "list_sessions",
                    Payload::empty(),
                )
                .await
                .map_err(host_error)?
            {
                ServiceOutput::Native(val) => match val.downcast::<ListSessionsRes>() {
                    Ok(arc) => Ok(Arc::try_unwrap(arc)
                        .unwrap_or_else(|a| (*a).clone())
                        .sessions),
                    Err(_) => Err(HostError::new("deserialize", "unexpected native sessions type")),
                },
                ServiceOutput::Payload(resp) => {
                    if resp.body.is_empty() {
                        Ok(Vec::new())
                    } else {
                        let parsed: ListSessionsRes = serde_json::from_slice(&resp.body)
                            .map_err(|error| HostError::new("deserialize", error.to_string()))?;
                        Ok(parsed.sessions)
                    }
                }
            }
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

impl PluginInstance for SidebarNativePlugin {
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
            let _ = ctx.provide_service(SERVICE)?;
            let host = ContextHost { ctx: ctx.clone() };
            api::mount(&host).await.map_err(kernel_error)?;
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

    fn invoke_native<'a>(
        &'a self,
        _caller: &'a Caller,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> NativeInvoke<'a> {
        if service != SERVICE || method != "render_ui" {
            return NativeInvoke::Unsupported(input);
        }
        NativeInvoke::Pending(Box::pin(async move {
            let ctx = self.context()?;
            let host = ContextHost { ctx };
            let value = request_json(&input)?;
            let surface = render::surface(&host, value).await.map_err(kernel_error)?;
            Ok(Arc::new(surface) as nacho_kernel::NativeValue)
        }))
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
            if service == SERVICE && method == "render_ui" {
                let surface = render::surface(&host, value).await.map_err(kernel_error)?;
                return Payload::json(&surface);
            }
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
