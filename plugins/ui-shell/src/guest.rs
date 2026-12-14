use std::sync::Mutex;

use nacho_contracts::topics;
use nacho_contracts::ui::{UiRenderReq, UiSlotUpdatedEvent};
use nacho_sdk::{Manifest, NachoPlugin, Payload, PluginCtx, PluginError};
use serde_json::Value;

use crate::api;
use crate::cache::SlotCache;
use crate::extensions::{self, CachedSlotMeta, RenderSlotReq, RenderSlotRes};
use crate::host::{Host, HostError, HostFuture, block_on};
use crate::manifest::{ID, PROVIDES, REQUIRES, SERVICE, VERSION};
use crate::render;
use crate::sync::{
    SUBSCRIBED_TOPICS, SyncCursor, SyncJournal, SyncOp, classify_event, is_stream_op, load_journal,
    save_journal,
};

#[derive(Clone, Copy)]
struct WasmHost {
    ctx: PluginCtx,
}

#[derive(Default)]
struct SyncState {
    journal: SyncJournal,
    cursor: SyncCursor,
}

struct ShellPlugin {
    cache: Mutex<SlotCache>,
    sync: Mutex<SyncState>,
}

impl Default for ShellPlugin {
    fn default() -> Self {
        Self {
            cache: Mutex::new(SlotCache::new()),
            sync: Mutex::new(SyncState::default()),
        }
    }
}

impl ShellPlugin {
    fn lock_cache(&self) -> std::sync::MutexGuard<'_, SlotCache> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_sync(&self) -> std::sync::MutexGuard<'_, SyncState> {
        self.sync.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn sync_from_storage(&self, host: &WasmHost) {
        let Some(journal) = block_on(load_journal(host)) else {
            return;
        };
        let mut cache = self.lock_cache();
        let mut sync = self.lock_sync();
        journal.apply_to(&mut cache, &mut sync.cursor);
    }

    fn record_op(&self, host: &WasmHost, op: SyncOp) -> Vec<String> {
        let is_stream = is_stream_op(&op);
        if is_stream && self.lock_cache().cached_meta().is_none() {
            let meta_version = self.lock_cache().meta_version();
            if let Ok(meta) = block_on(extensions::load_slot_meta(host)) {
                self.lock_cache().store_meta_only(meta_version, meta);
            }
        }
        let (legacy_slots, has_meta) = {
            let mut cache = self.lock_cache();
            let slots = cache.apply_sync_op(&op);
            (slots, cache.cached_meta().is_some())
        };
        if is_stream && legacy_slots.is_empty() && has_meta {
            return legacy_slots;
        }
        let snapshot = {
            let mut sync = self.lock_sync();
            if sync.journal.epoch == 0 {
                let prev = block_on(load_journal(host)).map_or(0, |j| j.epoch);
                sync.journal = SyncJournal::reset(prev);
            }
            sync.journal.record(op);
            sync.cursor.epoch = sync.journal.epoch;
            sync.cursor.seq = sync.journal.seq;
            sync.journal.clone()
        };
        block_on(save_journal(host, &snapshot));
        legacy_slots
    }

    fn load_meta(&self, host: &WasmHost) -> Result<(u64, CachedSlotMeta), PluginError> {
        let (version, cached) = {
            let cache = self.lock_cache();
            (cache.version(), cache.cached_meta())
        };
        let meta = match cached {
            Some(meta) => meta,
            None => block_on(extensions::load_slot_meta(host)).map_err(plugin_error)?,
        };
        Ok((version, meta))
    }

    fn render_window(&self, host: &WasmHost, input: &Payload) -> Result<Payload, PluginError> {
        self.sync_from_storage(host);
        let req = if input.body.is_empty() {
            UiRenderReq::default()
        } else {
            input.parse_json::<UiRenderReq>().unwrap_or_default()
        };
        self.lock_cache().apply_render_req(&req);
        let (version, meta) = self.load_meta(host)?;
        let surface = block_on(render::window_cached(host, &meta, &self.cache, version))
            .map_err(plugin_error)?;
        self.lock_cache().finish_render(version, meta);
        Payload::json(&surface)
    }

    fn render_single_slot(&self, host: &WasmHost, input: &Payload) -> Result<Payload, PluginError> {
        self.sync_from_storage(host);
        let req: RenderSlotReq = input.parse_json()?;
        if let Some(nodes) = self.lock_cache().slot_if_clean(&req.slot) {
            return Payload::json(&RenderSlotRes { nodes });
        }
        let (version, meta) = self.load_meta(host)?;
        let nodes = block_on(extensions::render_slot_with_meta(host, &meta, &req.slot));
        self.lock_cache().store_slot(version, &req.slot, nodes.clone());
        Payload::json(&RenderSlotRes { nodes })
    }

    fn list_extensions_cached(&self, host: &WasmHost) -> Result<Payload, PluginError> {
        self.sync_from_storage(host);
        let (meta_version, hit) = {
            let cache = self.lock_cache();
            (cache.meta_version(), cache.cached_extensions())
        };
        if let Some(extensions) = hit {
            return Payload::json(&extensions);
        }
        let extensions = block_on(extensions::list_extensions(host)).map_err(plugin_error)?;
        self.lock_cache()
            .store_extensions(meta_version, extensions.clone());
        Payload::json(&extensions)
    }

    fn notify_legacy_slots(&self, ctx: PluginCtx, slots: Vec<String>) {
        for slot_id in slots {
            let event = UiSlotUpdatedEvent {
                plugin_id: Some(ID.to_owned()),
                surface_id: Some(render::SURFACE_ID.to_owned()),
                slot_id: Some(slot_id),
                session_id: None,
                kind: Some("stream_legacy".to_owned()),
            };
            let _ = ctx.emit_json(topics::UI_SLOT_UPDATED, &event);
        }
    }
}

impl Host for WasmHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let ctx = self.ctx;
        Box::pin(async move {
            let payload = Payload::json(&input).map_err(host_error)?;
            let response = ctx
                .call_service(service, method, payload)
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
        let ctx = self.ctx;
        Box::pin(async move {
            let payload = Payload {
                content_type: Payload::JSON.to_owned(),
                body: input,
            };
            ctx.call_service(service, method, payload)
                .map(|response| response.body)
                .map_err(host_error)
        })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        let ctx = self.ctx;
        Box::pin(async move {
            let _ = ctx.emit_json(topic, &data).map_err(host_error)?;
            Ok(())
        })
    }
}

impl NachoPlugin for ShellPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: ID.to_owned(),
            version: VERSION.to_owned(),
            provides: PROVIDES.map(str::to_owned).to_vec(),
            requires: REQUIRES.map(str::to_owned).to_vec(),
        }
    }

    fn mount(&self, ctx: PluginCtx, _config: Payload) -> Result<(), PluginError> {
        let _ = ctx.provide_service(SERVICE)?;
        for topic in SUBSCRIBED_TOPICS {
            let _ = ctx.subscribe(topic)?;
        }
        let host = WasmHost { ctx };
        let prev_epoch = block_on(load_journal(&host)).map_or(0, |j| j.epoch);
        let journal = SyncJournal::reset(prev_epoch);
        self.lock_cache().mark_all_dirty();
        {
            let mut sync = self.lock_sync();
            sync.cursor = SyncCursor {
                epoch: journal.epoch,
                seq: journal.seq,
            };
            sync.journal = journal.clone();
        }
        block_on(save_journal(&host, &journal));
        block_on(api::mount(&host, true)).map_err(plugin_error)
    }

    fn unmount(&self, _ctx: PluginCtx) -> Result<(), PluginError> {
        self.lock_cache().mark_all_dirty();
        Ok(())
    }

    fn on_event(&self, ctx: PluginCtx, topic: &str, data: Payload) -> Result<(), PluginError> {
        let Some(op) = classify_event(topic, &data.body) else {
            return Ok(());
        };
        let host = WasmHost { ctx };
        let legacy_slots = self.record_op(&host, op);
        self.notify_legacy_slots(ctx, legacy_slots);
        Ok(())
    }

    fn invoke_service(
        &self,
        ctx: PluginCtx,
        service: &str,
        method: &str,
        input: Payload,
    ) -> Result<Payload, PluginError> {
        let host = WasmHost { ctx };
        if service == SERVICE && method == "render_ui" {
            return self.render_window(&host, &input);
        }
        if service == SERVICE && method == "render_slot" {
            return self.render_single_slot(&host, &input);
        }
        if service == SERVICE && method == "list_extensions" {
            return self.list_extensions_cached(&host);
        }
        let value = request_json(&input)?;
        let output =
            block_on(api::dispatch(&host, service, method, value)).map_err(plugin_error)?;
        if service == SERVICE && method == "ui_action" {
            let _ = self.record_op(&host, SyncOp::AllSlots);
        } else if service == SERVICE && method != "get_state" {
            let _ = self.record_op(&host, SyncOp::All);
        }
        Payload::json(&output)
    }
}

fn request_json(payload: &Payload) -> Result<Value, PluginError> {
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

fn host_error(error: PluginError) -> HostError {
    HostError::new(error.code, error.message)
}

fn plugin_error(error: HostError) -> PluginError {
    PluginError::new(error.code, error.message)
}

nacho_sdk::export_plugin!(ShellPlugin);
