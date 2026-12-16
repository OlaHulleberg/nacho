use std::sync::Mutex;

use nacho_contracts::topics;
use nacho_contracts::ui::{UiRenderReq, UiSlotUpdatedEvent};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::Value;

use crate::api;
use crate::cache::SlotCache;
use crate::extensions::{self, CachedSlotMeta, RenderSlotReq, RenderSlotRes};
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, SERVICE, VERSION};
use crate::render;
use crate::sync::{SUBSCRIBED_TOPICS, classify_event, should_sync_nav_history};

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

    async fn load_meta(&self, host: &ContextHost) -> Result<(u64, CachedSlotMeta), KernelError> {
        let (version, cached) = {
            let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            (cache.version(), cache.cached_meta())
        };
        let meta = match cached {
            Some(meta) => meta,
            None => extensions::load_slot_meta(host)
                .await
                .map_err(kernel_error)?,
        };
        Ok((version, meta))
    }

    async fn render_window(
        &self,
        host: &ContextHost,
        input: &Payload,
    ) -> Result<Payload, KernelError> {
        let req = if input.body.is_empty() {
            UiRenderReq::default()
        } else {
            input.parse_json::<UiRenderReq>().unwrap_or_default()
        };
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .apply_render_req(&req);
        let (version, meta) = self.load_meta(host).await?;
        let surface = render::window_cached(host, &meta, &self.cache, version)
            .await
            .map_err(kernel_error)?;
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .finish_render(version, meta);
        Payload::json(&surface)
    }

    async fn render_single_slot(
        &self,
        host: &ContextHost,
        input: &Payload,
    ) -> Result<Payload, KernelError> {
        let req: RenderSlotReq = input.parse_json()?;
        let hit = {
            let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.slot_if_clean(&req.slot)
        };
        if let Some(nodes) = hit {
            return Payload::json(&RenderSlotRes { nodes });
        }
        let (version, meta) = self.load_meta(host).await?;
        let nodes = render::single_slot(host, &meta, &self.cache, version, &req.slot).await;
        Payload::json(&RenderSlotRes { nodes })
    }

    async fn list_extensions_cached(&self, host: &ContextHost) -> Result<Payload, KernelError> {
        let (meta_version, hit) = {
            let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            (cache.meta_version(), cache.cached_extensions())
        };
        if let Some(extensions) = hit {
            return Payload::json(&extensions);
        }
        let extensions = extensions::list_extensions(host)
            .await
            .map_err(kernel_error)?;
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .store_extensions(meta_version, extensions.clone());
        Payload::json(&extensions)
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
                let limit = Some(std::time::Duration::from_secs(2));
                ctx.call_service_with_timeout(service, method, payload, limit).await
            } else {
                ctx.call_service(service, method, payload).await
            };
            Ok(response.map_err(host_error)?.body)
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

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        payload: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        let sync_history = should_sync_nav_history(topic, &payload.body);
        let legacy_slots = match classify_event(topic, &payload.body) {
            Some(op) => self
                .cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .apply_sync_op(&op),
            None => Vec::new(),
        };
        Box::pin(async move {
            if sync_history && let Ok(ctx) = self.context() {
                let host = ContextHost { ctx };
                let _ = crate::history::sync_from_storage(&host).await;
            }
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
                let output = api::dispatch(&host, service, method, value)
                    .await
                    .map_err(kernel_error)?;
                return Payload::json(&output);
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
            let output = api::dispatch(&host, service, method, value)
                .await
                .map_err(kernel_error)?;
            if method == "ui_action" {
                self.cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .mark_all_slots_dirty();
            } else if method != "get_state" {
                self.cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .mark_all_dirty();
            }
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
        KernelError::ServiceNotFound(service) => HostError::new("service_not_found", service),
        other => HostError::new("kernel", other.to_string()),
    }
}

fn kernel_error(error: HostError) -> KernelError {
    KernelError::plugin(error.code, error.message)
}
