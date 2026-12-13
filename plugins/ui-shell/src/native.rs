use std::sync::Mutex;

use nacho_contracts::topics;
use nacho_contracts::ui::{UiNode, UiPatchEvent, UiRenderReq, UiSlotUpdatedEvent};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::Value;

use crate::api;
use crate::cache::SlotCache;
use crate::extensions::{self, CachedSlotMeta, RenderSlotReq, RenderSlotRes};
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, SERVICE, VERSION};
use crate::render;
use crate::state;

const SUBSCRIBED_TOPICS: [&str; 16] = [
    topics::UI_UPDATED,
    topics::UI_SLOT_UPDATED,
    topics::UI_PATCH,
    topics::SESSION_EVENT,
    topics::AGENT_STEP,
    topics::AGENT_THINKING,
    topics::AGENT_DELTA,
    topics::AGENT_TOOL_CALL,
    topics::AGENT_TOOL_RESULT,
    topics::EXEC_OUTPUT,
    topics::AGENT_DONE,
    topics::AGENT_CANCELLED,
    topics::ORCHESTRATION_UPDATED,
    topics::SWARM_UPDATED,
    topics::GITHUB_UPDATED,
    topics::PLUGIN_DEACTIVATED,
];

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

    async fn render_slot_cached(
        &self,
        host: &ContextHost,
        meta: &CachedSlotMeta,
        version: u64,
        slot: &str,
    ) -> Vec<UiNode> {
        let hit = {
            let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.slot_if_clean(slot)
        };
        if let Some(nodes) = hit {
            return nodes;
        }
        let nodes = extensions::render_slot_with_meta(host, meta, slot).await;
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .store_slot(version, slot, nodes.clone());
        nodes
    }

    async fn render_window(
        &self,
        host: &ContextHost,
        input: &Payload,
    ) -> Result<Payload, KernelError> {
        if !input.body.is_empty()
            && let Ok(req) = input.parse_json::<UiRenderReq>()
        {
            self.cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .apply_render_req(&req);
        }
        let (version, meta) = self.load_meta(host).await?;
        let studio = state::load(host).await.unwrap_or_default();
        let main_slot = render::resolve_main_slot_from_views(&meta.views, &studio.active_view);
        let left = self
            .render_slot_cached(host, &meta, version, "left_rail")
            .await;
        let main = self
            .render_slot_cached(host, &meta, version, &main_slot)
            .await;
        let bar = self
            .render_slot_cached(host, &meta, version, "status_bar")
            .await;
        let overlay = self
            .render_slot_cached(host, &meta, version, "overlay")
            .await;
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .finish_render(version, meta);
        let left = render::visible_rail(&studio, left, &main);
        let surface = render::assemble_surface(left, main, bar, overlay);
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
        let nodes = self
            .render_slot_cached(host, &meta, version, &req.slot)
            .await;
        Payload::json(&RenderSlotRes { nodes })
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
        let legacy_slots = {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            match topic {
                topics::UI_PATCH => {
                    if let Ok(event) = payload.parse_json::<UiPatchEvent>() {
                        cache.on_patch_event(event);
                    }
                    Vec::new()
                }
                topics::UI_SLOT_UPDATED => {
                    let event = payload
                        .parse_json::<UiSlotUpdatedEvent>()
                        .unwrap_or_default();
                    cache.on_slot_updated(event);
                    Vec::new()
                }
                topics::AGENT_DELTA | topics::EXEC_OUTPUT => cache.on_stream_event(),
                topics::UI_UPDATED => {
                    if is_stream_ui_update(&payload) {
                        cache.on_stream_event()
                    } else {
                        cache.mark_all_dirty();
                        Vec::new()
                    }
                }
                topics::PLUGIN_DEACTIVATED => {
                    cache.mark_all_dirty();
                    Vec::new()
                }
                _ => {
                    cache.mark_all_slots_dirty();
                    Vec::new()
                }
            }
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
            let value = request_json(&input)?;
            let output = api::dispatch(&host, service, method, value)
                .await
                .map_err(kernel_error)?;
            if !matches!(method, "get_state" | "list_extensions") {
                self.cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .mark_all_dirty();
            }
            Payload::json(&output)
        })
    }
}

fn is_stream_ui_update(payload: &Payload) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(&payload.body) else {
        return false;
    };
    matches!(
        value.get("kind").and_then(Value::as_str),
        Some("stream" | "exec_stream")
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
    HostError::new("kernel", error.to_string())
}

fn kernel_error(error: HostError) -> KernelError {
    KernelError::plugin(error.code, error.message)
}
