use std::sync::{Arc, Mutex};

use nacho_contracts::topics;
use nacho_contracts::ui::{UiClientContext, UiNode, UiPatchEvent, UiSlotUpdatedEvent, UiSurface};
use nacho_kernel::{
    BoxFuture, Caller, Context, KernelError, Manifest, NativeInvoke, NativeValue, Payload,
    PluginInstance, ServiceOutput,
};
use serde_json::Value;

use crate::api;
use crate::cache::{CacheMode, ConversationCache, StreamEventOutcome};
use crate::chat;
use crate::events::subagents;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, PROVIDES, REQUIRES, SERVICE, VERSION};
use crate::render;

const SLOT_ID: &str = "center_stage";
const SUBSCRIBED_TOPICS: [&str; 17] = [
    topics::PERMISSIONS_UPDATED,
    chat::clock::TICK,
    topics::AGENT_DELTA,
    topics::EXEC_OUTPUT,
    topics::SESSION_EVENT,
    topics::AGENT_STEP,
    topics::AGENT_THINKING,
    topics::AGENT_TOOL_CALL,
    topics::AGENT_TOOL_RESULT,
    topics::AGENT_DONE,
    topics::AGENT_CANCELLED,
    topics::UI_UPDATED,
    topics::ORCHESTRATION_UPDATED,
    topics::SWARM_UPDATED,
    topics::GITHUB_UPDATED,
    topics::PLUGIN_DEACTIVATED,
    topics::UI_SLOT_UPDATED,
];

pub struct ConversationNativePlugin {
    host: Mutex<Option<ContextHost>>,
    cache: Mutex<ConversationCache>,
}

impl ConversationNativePlugin {
    pub fn new() -> Self {
        Self {
            host: Mutex::new(None),
            cache: Mutex::new(ConversationCache::new()),
        }
    }

    fn host(&self) -> Result<ContextHost, KernelError> {
        self.host
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or_else(|| {
                KernelError::plugin("not_mounted", "ui-conversation plugin is not mounted")
            })
    }

    fn classify_event(&self, topic: &str, payload: &Payload) -> (StreamEventOutcome, Option<String>) {
        if !matches!(
            topic,
            topics::AGENT_DELTA
                | topics::EXEC_OUTPUT
                | topics::UI_UPDATED
                | topics::UI_SLOT_UPDATED
        ) {
            self.cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .invalidate_full();
            return (StreamEventOutcome::NoOp, None);
        }
        let parsed = serde_json::from_slice::<Value>(&payload.body).ok();
        let sid = parsed
            .as_ref()
            .and_then(|v| v.get("session_id").and_then(Value::as_str))
            .map(str::to_owned);
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let outcome = match topic {
            topics::AGENT_DELTA => match (&sid, &parsed) {
                (Some(session_id), Some(value)) => {
                    let delta = value.get("delta").and_then(Value::as_str);
                    let text = value.get("text").and_then(Value::as_str);
                    cache.on_agent_delta(session_id, delta, text)
                }
                _ => StreamEventOutcome::NoOp,
            },
            topics::EXEC_OUTPUT => match (&sid, &parsed) {
                (Some(session_id), Some(value)) => {
                    let chunk = value
                        .get("chunk")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let call_id = value.get("call_id").and_then(Value::as_str);
                    cache.on_exec_output(session_id, call_id, chunk)
                }
                _ => StreamEventOutcome::NoOp,
            },
            topics::PERMISSIONS_UPDATED => {
                cache.invalidate_full();
                StreamEventOutcome::NoOp
            }
            topics::UI_UPDATED => cache.on_ui_updated(parsed.as_ref()),
            topics::UI_SLOT_UPDATED
                if parsed
                    .as_ref()
                    .and_then(|v| v.get("kind"))
                    .and_then(Value::as_str)
                    == Some("subagents_tick") =>
            {
                cache.invalidate_full();
                StreamEventOutcome::NoOp
            }
            topics::UI_SLOT_UPDATED => StreamEventOutcome::NoOp,
            _ => StreamEventOutcome::NoOp,
        };
        (outcome, sid)
    }

    async fn emit_outcome(&self, outcome: StreamEventOutcome, session_id: Option<String>) {
        let Ok(host) = self.host() else {
            return;
        };
        match outcome {
            StreamEventOutcome::NoOp => {}
            StreamEventOutcome::SlotUpdated => {
                let event = UiSlotUpdatedEvent {
                    plugin_id: Some(ID.to_owned()),
                    surface_id: Some(render::SURFACE_ID.to_owned()),
                    slot_id: Some(SLOT_ID.to_owned()),
                    session_id,
                    kind: Some("stream".to_owned()),
                };
                if let Ok(payload) = Payload::json(&event) {
                    let _ = host.ctx.emit(topics::UI_SLOT_UPDATED, payload).await;
                }
            }
            StreamEventOutcome::Patch(op) => {
                let event = UiPatchEvent {
                    plugin_id: Some(ID.to_owned()),
                    slot_id: Some(SLOT_ID.to_owned()),
                    ops: vec![op],
                };
                if let Ok(payload) = Payload::json(&event) {
                    let _ = host.ctx.emit(topics::UI_PATCH, payload).await;
                }
            }
        }
    }

    async fn render_cached_surface(
        &self,
        host: &ContextHost,
        client_context: Option<&UiClientContext>,
    ) -> Result<UiSurface, KernelError> {
        let (version, tail_plan) = {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            let version = cache.begin_render(client_context);
            (version, cache.cached_tail_plan())
        };
        if let Some((version, mode, mut frame)) = tail_plan {
            let fp = chat::subagents_fingerprint(host, frame.session_id.as_deref()).await;
            if mode != CacheMode::Clean && frame.subagents_fp == fp {
                if mode == CacheMode::TailReloadDrafts {
                    frame.live = chat::reload_live_drafts(host, frame.session_id.as_deref()).await;
                }
                let root = chat::assemble_stage_from_frame(&frame);
                self.cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .store_frame(version, Some(frame));
                return Ok(render::wrap_surface(root));
            }
        }
        let (surface, frame) = render::surface_with_frame(host, client_context)
            .await
            .map_err(kernel_error)?;
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .store_frame(version, frame);
        Ok(surface)
    }

    async fn render_cached(
        &self,
        host: &ContextHost,
        client_context: Option<&UiClientContext>,
    ) -> Result<Payload, KernelError> {
        let surface = self.render_cached_surface(host, client_context).await?;
        Payload::json(&surface)
    }
}

impl Default for ConversationNativePlugin {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone)]
struct ContextHost {
    ctx: Context,
    events: Arc<chat::EventsCache>,
}

impl Host for ContextHost {
    fn events_cache(&self) -> &chat::EventsCache {
        &self.events
    }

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

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        let ctx = self.ctx.clone();
        Box::pin(async move {
            let payload = Payload::json(&data).map_err(host_error)?;
            let _ = ctx.emit(topic, payload).await.map_err(host_error)?;
            Ok(())
        })
    }
}

impl PluginInstance for ConversationNativePlugin {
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
                .invalidate_full();
            let host = ContextHost {
                ctx,
                events: Arc::default(),
            };
            api::mount(&host, true).await.map_err(kernel_error)?;
            *self.host.lock().unwrap_or_else(|error| error.into_inner()) = Some(host);
            Ok(())
        })
    }

    fn try_on_event_sync(&self, topic: &str, payload: &Payload) -> bool {
        if matches!(
            topic,
            chat::clock::TICK | topics::AGENT_DELTA | topics::EXEC_OUTPUT | topics::UI_UPDATED
        ) {
            return false;
        }
        let _ = self.classify_event(topic, payload);
        true
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        payload: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        if topic == chat::clock::TICK {
            return Box::pin(async move {
                let host = self.host()?;
                chat::clock::tick(&host).await;
                Ok(())
            });
        }
        let (outcome, session_id) = self.classify_event(topic, &payload);
        Box::pin(async move {
            self.emit_outcome(outcome, session_id).await;
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            if let Ok(host) = self.host() {
                chat::clock::stop(&host).await;
                subagents::stop_timer(&host).await;
            }
            *self.host.lock().unwrap_or_else(|error| error.into_inner()) = None;
            self.cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .invalidate_full();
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
            let host = self.host()?;
            let value = request_json(&input)?;
            let client_context = render::client_context(&value).map_err(kernel_error)?;
            let surface = self
                .render_cached_surface(&host, client_context.as_ref())
                .await?;
            Ok(Arc::new(surface) as NativeValue)
        }))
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
            if service == SERVICE && method == "render_ui" {
                let client_context = render::client_context(&value).map_err(kernel_error)?;
                return self.render_cached(&host, client_context.as_ref()).await;
            }
            let download = method == "ui_action" && value["action_id"] == "download_file";
            let output = api::dispatch(&host, service, method, value)
                .await
                .map_err(kernel_error)?;
            if download {
                return Payload::json(&output);
            }
            self.cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .invalidate_full();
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
