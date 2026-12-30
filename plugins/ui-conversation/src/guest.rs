use std::sync::Mutex;

use crate::events::subagents;
use crate::generation::{bump_action_gen, frame_updated, load_action_gen};
use nacho_contracts::topics;
use nacho_contracts::ui::UiClientContext;
use nacho_sdk::{Manifest, NachoPlugin, Payload, PluginCtx, PluginError, poll_once};
use serde_json::Value;

use crate::api;
use crate::cache::{ConversationCache, StreamFastKey};
use crate::chat;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, SERVICE, VERSION};
use crate::pending;
use crate::render;
use crate::state;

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

    fn render_cached(
        &self,
        host: &WasmHost,
        client_context: Option<&UiClientContext>,
    ) -> Result<Payload, PluginError> {
        let version = self.lock_cache().begin_render(client_context);
        let studio = poll_once(state::load(host))?.map_err(plugin_error)?;
        if studio.active_view == state::CHAT {
            let sid = studio.selected_session_id.as_deref();
            let action_gen = poll_once(load_action_gen(host))?;
            let tasks = poll_once(chat::load_task_views(host, sid))?;
            let expanded = poll_once(subagents::load_expanded(host))?;
            let subagents_fp = subagents::cache_fingerprint(&tasks, &expanded, subagents::now_ms());
            if let Some(surface) = self.try_fast_stream_render(
                host,
                &studio,
                action_gen,
                subagents_fp,
            )? {
                return Payload::json(&surface);
            }
            let (node, frame, info) = poll_once(chat::stage_with_frame_info_preloaded(
                host,
                Some((tasks, expanded)),
                client_context,
            ))?
            .map_err(plugin_error)?;
            let fast_key = info.events_fp.filter(|_| info.running).map(|events_fp| StreamFastKey {
                studio_fp: chat::studio_fingerprint(&studio),
                events_fp,
                action_gen,
                has_pending: info.has_pending,
                subagents_fp: info.subagents_fp,
            });
            self.lock_cache()
                .store_fast_frame(version, Some(frame), fast_key);
            return Payload::json(&render::wrap_surface(node));
        }
        self.lock_cache().invalidate_full();
        let surface = poll_once(render::surface(host, client_context))?.map_err(plugin_error)?;
        Payload::json(&surface)
    }

    fn try_fast_stream_render(
        &self,
        host: &WasmHost,
        studio: &state::StudioState,
        action_gen: u64,
        subagents_fp: u64,
    ) -> Result<Option<nacho_contracts::ui::UiSurface>, PluginError> {
        let sid = studio.selected_session_id.as_deref();
        if !self.lock_cache().has_fast_frame(sid) {
            return Ok(None);
        }
        let has_pending = poll_once(pending::load(host, sid))?.is_some();
        let Some(events_fp) = poll_once(chat::events_fingerprint(host, sid))? else {
            return Ok(None);
        };
        let key = StreamFastKey {
            studio_fp: chat::studio_fingerprint(studio),
            events_fp,
            action_gen,
            has_pending,
            subagents_fp,
        };
        let Some((version, mut frame)) = self.lock_cache().matching_fast_frame(sid, key) else {
            return Ok(None);
        };
        let Some(live) = poll_once(chat::reload_live_drafts_if_running(host, sid))? else {
            return Ok(None);
        };
        frame.live = live;
        let root = chat::assemble_stage_from_frame(&frame);
        self.lock_cache()
            .store_fast_frame(version, Some(frame), Some(key));
        Ok(Some(render::wrap_surface(root)))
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
        ctx.subscribe(topics::PERMISSIONS_UPDATED)?;
        ctx.subscribe(topics::UI_UPDATED)?;
        ctx.subscribe(chat::clock::TICK)?;
        self.lock_cache().invalidate_full();
        let host = WasmHost { ctx };
        poll_once(api::mount(&host, false))?.map_err(plugin_error)
    }

    fn unmount(&self, ctx: PluginCtx) -> Result<(), PluginError> {
        let host = WasmHost { ctx };
        poll_once(chat::clock::stop(&host))?;
        poll_once(subagents::stop_timer(&host))?;
        self.lock_cache().invalidate_full();
        Ok(())
    }

    fn on_event(&self, ctx: PluginCtx, topic: &str, data: Payload) -> Result<(), PluginError> {
        if topic == chat::clock::TICK {
            poll_once(chat::clock::tick(&WasmHost { ctx }))?;
        } else if topic == topics::PERMISSIONS_UPDATED
            || topic == topics::UI_UPDATED
                && poll_once(frame_updated(&WasmHost { ctx }, &data.body))?
        {
            self.lock_cache().invalidate_full();
        }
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
        let value = request_json(&input)?;
        if service == SERVICE && method == "render_ui" {
            let client_context = render::client_context(&value).map_err(plugin_error)?;
            return self.render_cached(&host, client_context.as_ref());
        }
        let download = method == "ui_action" && value["action_id"] == "download_file";
        let output =
            poll_once(api::dispatch(&host, service, method, value))?.map_err(plugin_error)?;
        if download {
            return Payload::json(&output);
        }
        self.lock_cache().invalidate_full();
        poll_once(bump_action_gen(&host))?;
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
