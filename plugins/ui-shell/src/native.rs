use std::sync::{Arc, Mutex};

use nacho_contracts::topics;
use nacho_contracts::ui::{UiRenderReq, UiSlotUpdatedEvent, UiSurface};
use nacho_kernel::{
    BoxFuture, Caller, Context, KernelError, Manifest, NativeInvoke, NativeValue, Payload,
    PluginInstance, ServiceOutput,
};
use serde_json::Value;

use crate::api;
use crate::cache::SlotCache;
use crate::extensions;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, SERVICE, VERSION};
use crate::render;
use crate::sync::{SUBSCRIBED_TOPICS, classify_event};

pub struct ShellNativePlugin {
    ctx: Mutex<Option<Context>>,
    cache: Mutex<SlotCache>,
}

impl ShellNativePlugin {
    pub fn new() -> Self {
        Self {
            ctx: Mutex::new(None),
            cache: Mutex::new(SlotCache::new()),
        }
    }

    fn context(&self) -> Result<Context, KernelError> {
        self.ctx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| KernelError::plugin("not_mounted", "ui-shell plugin is not mounted"))
    }

    async fn render_window_surface(
        &self,
        host: &ContextHost,
        input: &Payload,
    ) -> Result<UiSurface, KernelError> {
        let req = if input.body.is_empty() {
            UiRenderReq::default()
        } else {
            input
                .parse_json::<Option<UiRenderReq>>()?
                .unwrap_or_default()
        };
        if req.bypass_cache {
            let cache = Mutex::new(SlotCache::new());
            return render::window(host, &cache, req)
                .await
                .map_err(kernel_error);
        }
        render::window(host, &self.cache, req)
            .await
            .map_err(kernel_error)
    }

    async fn render_window(
        &self,
        host: &ContextHost,
        input: &Payload,
    ) -> Result<Payload, KernelError> {
        let surface = self.render_window_surface(host, input).await?;
        Payload::json(&surface)
    }

    async fn render_single_slot(
        &self,
        host: &ContextHost,
        input: &Payload,
    ) -> Result<Payload, KernelError> {
        let slot = render::single_slot(host, &self.cache, input.parse_json()?)
            .await
            .map_err(kernel_error)?;
        Payload::json(&slot)
    }

    fn serve_native_slot<'a>(&'a self, input: Payload) -> NativeInvoke<'a> {
        let req: nacho_contracts::ui::UiClientRequest<extensions::RenderSlotReq> =
            match input.parse_json() {
                Ok(req) => req,
                Err(err) => return NativeInvoke::Ready(Err(err)),
            };
        let hit = {
            let guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            let key = guard.render_key(req.client_context.as_ref());
            guard.slot_if_clean(key, req.request.slot.as_str())
        };
        if let Some(nodes) = hit {
            return NativeInvoke::Ready(Ok(Arc::new(nodes) as NativeValue));
        }
        NativeInvoke::Pending(Box::pin(async move {
            let ctx = self.context()?;
            let host = ContextHost { ctx };
            let slot = render::single_slot(&host, &self.cache, req)
                .await
                .map_err(kernel_error)?;
            Ok(Arc::new(slot.nodes) as NativeValue)
        }))
    }

    async fn list_extensions_cached(&self, host: &ContextHost) -> Result<Payload, KernelError> {
        let (meta_version, hit) = {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            (cache.meta_version(), cache.cached_extensions_bytes())
        };
        if let Some(body) = hit {
            return Ok(Payload {
                content_type: "application/json".to_owned(),
                body,
            });
        }
        let extensions = extensions::list_extensions(host)
            .await
            .map_err(kernel_error)?;
        let body = serde_json::to_vec(&extensions)
            .map_err(|e| KernelError::Serialization(e.to_string()))?;
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .store_extensions_bytes(meta_version, extensions, std::sync::Arc::from(body.as_slice()));
        Ok(Payload {
            content_type: "application/json".to_owned(),
            body,
        })
    }

    async fn notify_legacy_slots(&self, slots: Vec<String>) {
        if slots.is_empty() {
            return;
        }
        let Ok(ctx) = self.context() else {
            return;
        };
        for slot_id in slots {
            let event = UiSlotUpdatedEvent {
                plugin_id: Some(ID.to_owned()),
                surface_id: Some(render::SURFACE_ID.to_owned()),
                slot_id: Some(slot_id),
                session_id: None,
                kind: Some("stream_legacy".to_owned()),
            };
            if let Ok(payload) = Payload::json(&event) {
                let _ = ctx.emit(topics::UI_SLOT_UPDATED, payload).await;
            }
        }
    }
}

impl Default for ShellNativePlugin {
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
            let response = if method == "render_ui" {
                let limit = Some(std::time::Duration::from_secs(5));
                ctx.call_service_with_timeout(service, method, payload, limit).await
            } else {
                ctx.call_service(service, method, payload).await
            };
            Ok(response.map_err(host_error)?.body)
        })
    }

    fn prefers_native_surfaces(&self) -> bool {
        true
    }

    fn call_surface<'a>(
        &'a self,
        service: &'a str,
        input: Vec<u8>,
    ) -> HostFuture<'a, Result<Option<UiSurface>, HostError>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            let payload = Payload {
                content_type: "application/json".to_owned(),
                body: input,
            };
            let limit = Some(std::time::Duration::from_secs(5));
            match ctx
                .call_service_native_with_timeout(service, "render_ui", payload, limit)
                .await
                .map_err(host_error)?
            {
                ServiceOutput::Native(val) => decode_native_surface(val),
                ServiceOutput::Payload(resp) => {
                    if resp.body.is_empty() {
                        Ok(None)
                    } else {
                        serde_json::from_slice(&resp.body)
                            .map_err(|error| HostError::new("deserialize", error.to_string()))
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

fn decode_native_surface(val: NativeValue) -> Result<Option<UiSurface>, HostError> {
    match val.downcast::<UiSurface>() {
        Ok(arc) => Ok(Some(Arc::try_unwrap(arc).unwrap_or_else(|a| (*a).clone()))),
        Err(val) => match val.downcast::<Option<UiSurface>>() {
            Ok(arc) => Ok(Arc::try_unwrap(arc).unwrap_or_else(|a| (*a).clone())),
            Err(_) => Err(HostError::new("deserialize", "unexpected native surface type")),
        },
    }
}

impl PluginInstance for ShellNativePlugin {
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
            for topic in SUBSCRIBED_TOPICS {
                let _ = ctx.subscribe(topic)?;
            }
            self.cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .mark_all_dirty();
            let host = ContextHost { ctx: ctx.clone() };
            api::mount(&host, true).await.map_err(kernel_error)?;
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = Some(ctx);
            Ok(())
        })
    }

    fn try_on_event_sync(&self, topic: &str, payload: &Payload) -> bool {
        if matches!(
            topic,
            topics::AGENT_DELTA | topics::EXEC_OUTPUT | topics::UI_UPDATED
        ) {
            return false;
        }
        if let Some(op) = classify_event(topic, &payload.body) {
            let _ = self
                .cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .apply_sync_op(&op);
        }
        true
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        payload: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        let legacy_slots = match classify_event(topic, &payload.body) {
            Some(op) => self
                .cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .apply_sync_op(&op),
            None => Vec::new(),
        };
        Box::pin(async move {
            self.notify_legacy_slots(legacy_slots).await;
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            *self.ctx.lock().unwrap_or_else(|error| error.into_inner()) = None;
            self.cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .mark_all_dirty();
            Ok(())
        })
    }

    fn try_invoke_sync(
        &self,
        _caller: &nacho_kernel::Caller,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Result<Payload, KernelError>, Payload> {
        if service == SERVICE
            && method == "list_extensions"
            && !nacho_kernel::dispatch::is_staging()
            && let Some(body) = self
                .cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cached_extensions_bytes()
        {
            return Ok(Ok(Payload {
                content_type: "application/json".to_owned(),
                body,
            }));
        }
        Err(input)
    }

    fn invoke_native<'a>(
        &'a self,
        _caller: &'a Caller,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> NativeInvoke<'a> {
        if service != SERVICE || nacho_kernel::dispatch::is_staging() {
            return NativeInvoke::Unsupported(input);
        }
        if method == "render_ui" {
            return NativeInvoke::Pending(Box::pin(async move {
                let ctx = self.context()?;
                let host = ContextHost { ctx };
                let surface = self.render_window_surface(&host, &input).await?;
                Ok(Arc::new(surface) as NativeValue)
            }));
        }
        if method == "render_slot" {
            return self.serve_native_slot(input);
        }
        NativeInvoke::Unsupported(input)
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
            if nacho_kernel::dispatch::is_staging() {
                let value = request_json(&input)?;
                let outcome = api::dispatch(&host, service, method, value)
                    .await
                    .map_err(kernel_error)?;
                return Payload::json(&outcome.value);
            }
            if service == SERVICE && method == "render_ui" {
                return self.render_window(&host, &input).await;
            }
            if service == SERVICE && method == "render_slot" {
                return self.render_single_slot(&host, &input).await;
            }
            if service == SERVICE && method == "list_extensions" {
                return self.list_extensions_cached(&host).await;
            }
            let value = request_json(&input)?;
            let outcome = api::dispatch(&host, service, method, value)
                .await
                .map_err(kernel_error)?;
            match outcome.invalidation {
                api::Invalidation::AllSlots => {
                    self.cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .mark_all_slots_dirty();
                }
                api::Invalidation::All => {
                    self.cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .mark_all_dirty();
                }
                api::Invalidation::None => {}
            }
            Payload::json(&outcome.value)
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
        KernelError::ServiceNotFound(service) => HostError::new("service_not_found", service),
        other => HostError::new("kernel", other.to_string()),
    }
}

fn kernel_error(error: HostError) -> KernelError {
    KernelError::plugin(error.code, error.message)
}
