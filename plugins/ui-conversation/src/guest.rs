use std::sync::Mutex;

use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use nacho_sdk::{Manifest, NachoPlugin, Payload, PluginCtx, PluginError};
use serde_json::{Value, json};

use crate::api;
use crate::cache::{ConversationCache, StreamFastKey};
use crate::chat;
use crate::host::{Host, HostError, HostFuture, block_on, call_json, call_void};
use crate::manifest::{ID, PROVIDES, REQUIRES, SERVICE, VERSION};
use crate::pending;
use crate::render;
use crate::state;

const SYNC_NAMESPACE: &str = "ui_conv_sync";
const SYNC_GEN_KEY: &str = "gen";

#[derive(Clone, Copy)]
struct WasmHost {
    ctx: PluginCtx,
}

struct ConversationPlugin {
    cache: Mutex<ConversationCache>,
}

impl Default for ConversationPlugin {
    fn default() -> Self {
        Self {
            cache: Mutex::new(ConversationCache::new()),
        }
    }
}

impl ConversationPlugin {
    fn lock_cache(&self) -> std::sync::MutexGuard<'_, ConversationCache> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn render_cached(&self, host: &WasmHost) -> Result<Payload, PluginError> {
        let studio = block_on(state::load(host)).map_err(plugin_error)?;
        if studio.active_view == state::CHAT {
            let sid = studio.selected_session_id.as_deref();
            let action_gen = block_on(load_action_gen(host));
            if let Some(surface) = self.try_fast_stream_render(host, &studio, sid, action_gen) {
                return Payload::json(&surface);
            }
            let version = self.lock_cache().version();
            let (node, frame, info) =
                block_on(chat::stage_with_frame_info(host)).map_err(plugin_error)?;
            let fast_key = info.running.then(|| StreamFastKey {
                studio_fp: chat::studio_fingerprint(&studio),
                events_fp: info.events_fp,
                action_gen,
                has_pending: info.has_pending,
            });
            self.lock_cache()
                .store_fast_frame(version, Some(frame), fast_key);
            return Payload::json(&render::wrap_surface(node));
        }
        self.lock_cache().invalidate_full();
        let surface = block_on(render::surface(host)).map_err(plugin_error)?;
        Payload::json(&surface)
    }

    fn try_fast_stream_render(
        &self,
        host: &WasmHost,
        studio: &state::StudioState,
        sid: Option<&str>,
        action_gen: u64,
    ) -> Option<nacho_contracts::ui::UiSurface> {
        if !self.lock_cache().has_fast_frame(sid) {
            return None;
        }
        let has_pending = block_on(pending::load(host, sid)).is_some();
        let events_fp = block_on(chat::events_fingerprint(host, sid));
        let key = StreamFastKey {
            studio_fp: chat::studio_fingerprint(studio),
            events_fp,
            action_gen,
            has_pending,
        };
        let (version, mut frame) = self.lock_cache().matching_fast_frame(sid, key)?;
        let live = block_on(chat::reload_live_drafts_if_running(host, sid))?;
        frame.live = live;
        let root = chat::assemble_stage_from_frame(&frame);
        self.lock_cache()
            .store_fast_frame(version, Some(frame), Some(key));
        Some(render::wrap_surface(root))
    }
}

async fn load_action_gen<H: Host>(host: &H) -> u64 {
    let req = KvGetReq {
        namespace: SYNC_NAMESPACE.to_owned(),
        key: SYNC_GEN_KEY.to_owned(),
    };
    call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &req)
        .await
        .ok()
        .and_then(|res| res.value)
        .and_then(|val| val.as_u64())
        .unwrap_or(0)
}

async fn bump_action_gen<H: Host>(host: &H) {
    let next = load_action_gen(host).await.saturating_add(1);
    let req = KvPutReq {
        namespace: SYNC_NAMESPACE.to_owned(),
        key: SYNC_GEN_KEY.to_owned(),
        value: json!(next),
    };
    let _ = call_void(host, services::STORAGE, "kv_put", &req).await;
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
        body: Vec<u8>,
    ) -> HostFuture<'a, Result<Vec<u8>, HostError>> {
        let ctx = self.ctx;
        Box::pin(async move {
            let payload = Payload {
                content_type: Payload::JSON.to_owned(),
                body,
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

impl NachoPlugin for ConversationPlugin {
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
        self.lock_cache().invalidate_full();
        let host = WasmHost { ctx };
        block_on(api::mount(&host, false)).map_err(plugin_error)
    }

    fn unmount(&self, _ctx: PluginCtx) -> Result<(), PluginError> {
        self.lock_cache().invalidate_full();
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
            return self.render_cached(&host);
        }
        let value = request_json(&input)?;
        let output =
            block_on(api::dispatch(&host, service, method, value)).map_err(plugin_error)?;
        self.lock_cache().invalidate_full();
        block_on(bump_action_gen(&host));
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

nacho_sdk::export_plugin!(ConversationPlugin);
