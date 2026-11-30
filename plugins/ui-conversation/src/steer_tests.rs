use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use nacho_contracts::agent::{LoopPhase, RunTurnReq, SteerReq, TurnRes};
use nacho_contracts::runtime::{
    GetThreadRuntimeReq, ListRuntimesRes, RuntimeReadiness, RuntimeTarget, ThreadRuntimeRes,
};
use nacho_contracts::services;
use nacho_contracts::session::{GetEventsReq, SessionEvent};
use nacho_contracts::storage::{KvGetReq, KvPutReq};
use nacho_contracts::tools::{TurnStatusReq, TurnStatusRes};
use nacho_contracts::ui::{ButtonVariant, UiActionRes, UiNode, UiSurface};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::SERVICE;

#[derive(Default)]
struct SteerHost {
    store: Mutex<BTreeMap<(String, String), Value>>,
    events: Mutex<BTreeMap<String, Vec<SessionEvent>>>,
    running: AtomicBool,
    remote: AtomicBool,
    turns: Mutex<Vec<RunTurnReq>>,
    steers: Mutex<Vec<SteerReq>>,
}

impl SteerHost {
    fn seed_session(&self, session_id: &str, running: bool, events: Vec<SessionEvent>) {
        self.running.store(running, Ordering::SeqCst);
        self.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                ("ui_state".to_owned(), "studio".to_owned()),
                json!({ "selected_session_id": session_id }),
            );
        if !events.is_empty() {
            self.events
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(session_id.to_owned(), events);
        }
    }

    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => self.kv_get(input),
            (services::STORAGE, "kv_put") => self.kv_put(input),
            (services::SESSION, "list_sessions") => Ok(json!({ "sessions": [] })),
            (services::SESSION, "get_events") => self.get_events(input),
            (services::WORKSPACE, "snapshot") => Ok(json!({ "files": {} })),
            (services::PROVIDERS, "get_state") => Ok(mock_provider_state()),
            (services::PROVIDERS, "resolve_model") => Ok(mock_resolved_model()),
            (services::PROJECTS, "list") => Ok(json!({ "projects": [], "active_project_id": null })),
            (services::PROJECTS, "git_status") => Ok(json!({ "is_repo": false, "files": [] })),
            (services::PROJECTS, "bind_session") => Ok(Value::Null),
            (services::RUNTIMES, "list") => Ok(json!(mock_runtimes())),
            (services::RUNTIMES, "get_thread_runtime") => self.get_thread_runtime(input),
            (services::RUNTIMES, "set_thread_runtime") => Ok(Value::Null),
            (services::RUNTIMES, "run_turn") => self.run_turn(input),
            (services::LOOP, "turn_status") => self.turn_status(input),
            (services::LOOP, "steer") => self.steer(input),
            _ => Err(HostError::new("unknown", format!("{service}.{method}"))),
        }
    }

    fn kv_get(&self, input: Value) -> Result<Value, HostError> {
        let req: KvGetReq = decode(input)?;
        let val = self
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(req.namespace, req.key))
            .cloned();
        Ok(json!({ "value": val }))
    }

    fn kv_put(&self, input: Value) -> Result<Value, HostError> {
        let req: KvPutReq = decode(input)?;
        self.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((req.namespace, req.key), req.value);
        Ok(Value::Null)
    }

    fn get_events(&self, input: Value) -> Result<Value, HostError> {
        let req: GetEventsReq = decode(input)?;
        let events = self
            .events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&req.session_id)
            .cloned()
            .unwrap_or_default();
        Ok(json!({ "events": events }))
    }

    fn turn_status(&self, input: Value) -> Result<Value, HostError> {
        let req: TurnStatusReq = decode(input)?;
        Ok(json!(TurnStatusRes {
            session_id: req.session_id,
            running: self.running.load(Ordering::SeqCst),
            step: 1,
            detail: None,
        }))
    }

    fn run_turn(&self, input: Value) -> Result<Value, HostError> {
        let req: RunTurnReq = decode(input)?;
        let session_id = req.session_id.clone();
        self.turns.lock().unwrap_or_else(|e| e.into_inner()).push(req);
        Ok(json!(TurnRes {
            session_id,
            turn_id: 1,
            step: 1,
            phase: LoopPhase::Completed {
                answer: "done".to_owned(),
            },
            steps_executed: 1,
        }))
    }

    fn steer(&self, input: Value) -> Result<Value, HostError> {
        let req: SteerReq = decode(input)?;
        self.steers.lock().unwrap_or_else(|e| e.into_inner()).push(req);
        Ok(Value::Null)
    }

    fn get_thread_runtime(&self, input: Value) -> Result<Value, HostError> {
        let req: GetThreadRuntimeReq = decode(input)?;
        let runtime_id = if self.remote.load(Ordering::SeqCst) {
            "remote-box"
        } else {
            "local"
        };
        Ok(json!(ThreadRuntimeRes {
            session_id: req.session_id,
            runtime_id: runtime_id.to_owned(),
        }))
    }
}

impl Host for SteerHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let result = self.handle(service, method, input);
        Box::pin(async move { result })
    }

    fn emit<'a>(&'a self, _topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

fn mock_provider_state() -> Value {
    json!({
        "providers": [{
            "id": "mock",
            "plugin_id": "nacho.provider.mock",
            "service": "service.provider.mock",
            "label": "Mock",
            "protocol": "mock",
            "default_base_url": "",
            "requires_key": false,
            "env_var": null,
            "models": ["mock-model"],
            "key_source": "not_required"
        }],
        "active_provider_id": "mock",
        "active_model": "mock-model",
        "ready": true
    })
}

fn mock_resolved_model() -> Value {
    json!({
        "config": {
            "provider": "mock",
            "model": "mock-model",
            "base_url": null,
            "api_key": null,
            "max_tokens": null
        },
        "provider_label": "Mock",
        "supports_vision": true,
        "ready": true
    })
}

fn runtime_target(id: &str, plugin_id: &str) -> RuntimeTarget {
    RuntimeTarget {
        id: id.to_owned(),
        plugin_id: plugin_id.to_owned(),
        service: format!("service.{id}"),
        label: id.to_owned(),
        icon: "laptop".to_owned(),
        description: String::new(),
        priority: 0,
        readiness: RuntimeReadiness::Ready,
        status_detail: None,
        connect_action: None,
        connect_label: None,
        disconnect_action: None,
        deploy_plan: None,
        inventory: None,
    }
}

fn mock_runtimes() -> ListRuntimesRes {
    ListRuntimesRes {
        runtimes: vec![
            runtime_target("local", "nacho.runtime.local"),
            runtime_target("remote-box", "nacho.runtime.remote"),
        ],
        default_runtime_id: "local".to_owned(),
    }
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, HostError> {
    serde_json::from_value(value).map_err(|e| HostError::new("decode", e.to_string()))
}

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
    }
}

fn user_event(session_id: &str, seq: u64, content: &str) -> SessionEvent {
    SessionEvent {
        seq,
        session_id: session_id.to_owned(),
        kind: "user_message".to_owned(),
        payload: json!({ "content": content }),
    }
}

fn render_surface(host: &SteerHost) -> Result<UiSurface, HostError> {
    let val = block_on(api::dispatch(host, SERVICE, "render_ui", Value::Null))?;
    decode(val)
}

fn send_prompt_action(host: &SteerHost, prompt: &str) -> Result<UiActionRes, HostError> {
    let req = json!({
        "surface_id": "center-stage",
        "plugin_id": "nacho.ui.conversation",
        "service": SERVICE,
        "action_id": "send_prompt",
        "payload": { "fields": { "prompt": prompt } },
    });
    let val = block_on(api::dispatch(host, SERVICE, "ui_action", req))?;
    decode(val)
}

fn find_composer(node: &UiNode) -> Option<&UiNode> {
    match node {
        UiNode::Composer { .. } => Some(node),
        UiNode::Box { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Collapsible { children, .. } => children.iter().find_map(find_composer),
        _ => None,
    }
}

fn action_button_meta(node: &UiNode) -> Option<(&str, &str, ButtonVariant, Option<&str>)> {
    match node {
        UiNode::ActionButton {
            id,
            action_id,
            variant,
            tooltip,
            ..
        } => Some((id.as_str(), action_id.as_str(), *variant, tooltip.as_deref())),
        _ => None,
    }
}

#[test]
fn composer_shows_stop_and_send_while_running() {
    let host = SteerHost::default();
    host.seed_session(
        "sess-run",
        true,
        vec![user_event("sess-run", 1, "working")],
    );
    let surface = render_surface(&host).expect("render running");
    let Some(UiNode::Composer {
        action_id,
        bottom_right,
        ..
    }) = find_composer(&surface.root)
    else {
        panic!("expected composer node");
    };
    assert_eq!(action_id, "send_prompt");
    assert_eq!(bottom_right.len(), 2);
    assert_eq!(
        action_button_meta(&bottom_right[0]),
        Some(("conv-stop", "stop_turn", ButtonVariant::CircleStop, Some("Stop generating")))
    );
    assert_eq!(
        action_button_meta(&bottom_right[1]),
        Some((
            "conv-send",
            "send_prompt",
            ButtonVariant::CircleSend,
            Some("Send follow-up message (Enter)")
        ))
    );

    host.running.store(false, Ordering::SeqCst);
    let idle = render_surface(&host).expect("render idle");
    let Some(UiNode::Composer {
        placeholder,
        bottom_right,
        ..
    }) = find_composer(&idle.root)
    else {
        panic!("expected idle composer node");
    };
    assert_eq!(
        placeholder,
        "Ask anything, @ to mention files, / for commands"
    );
    assert_eq!(bottom_right.len(), 1);
    assert_eq!(
        action_button_meta(&bottom_right[0]),
        Some(("conv-send", "send_prompt", ButtonVariant::CircleSend, Some("Send message (Enter)")))
    );
}

#[test]
fn send_prompt_while_running_calls_loop_steer() {
    let host = SteerHost::default();
    host.seed_session(
        "sess-steer",
        true,
        vec![user_event("sess-steer", 1, "initial prompt")],
    );
    let res = send_prompt_action(&host, "follow up please").expect("send steer");
    assert!(res.ok);
    assert_eq!(res.data, Value::Null);
    let steers = host.steers.lock().expect("steers");
    assert_eq!(steers.len(), 1);
    assert_eq!(steers[0].session_id, "sess-steer");
    assert_eq!(steers[0].prompt, "follow up please");
    assert!(host.turns.lock().expect("turns").is_empty());

    host.events
        .lock()
        .expect("events")
        .entry("sess-steer".to_owned())
        .or_default()
        .push(user_event("sess-steer", 2, "follow up please"));
    let tree = block_on(api::dispatch(&host, SERVICE, "render_ui", Value::Null))
        .expect("render after drain")
        .to_string();
    assert!(tree.contains("follow up please"));
}

#[test]
fn send_prompt_while_idle_calls_run_turn() {
    let host = SteerHost::default();
    host.seed_session("sess-idle", false, Vec::new());
    let res = send_prompt_action(&host, "start fresh").expect("send turn");
    assert!(res.ok);
    let turns = host.turns.lock().expect("turns");
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].session_id, "sess-idle");
    assert_eq!(turns[0].prompt, "start fresh");
    assert!(host.steers.lock().expect("steers").is_empty());
}

#[test]
fn composer_shows_only_stop_while_running_on_a_non_local_runtime() {
    let host = SteerHost::default();
    host.seed_session("sess-remote", true, vec![user_event("sess-remote", 1, "working")]);
    host.remote.store(true, Ordering::SeqCst);
    let surface = render_surface(&host).expect("render remote");
    let Some(UiNode::Composer { bottom_right, .. }) = find_composer(&surface.root) else {
        panic!("expected composer node");
    };
    assert_eq!(bottom_right.len(), 1);
    assert_eq!(
        action_button_meta(&bottom_right[0]),
        Some(("conv-stop", "stop_turn", ButtonVariant::CircleStop, Some("Stop generating")))
    );
}

#[test]
fn steer_is_refused_on_a_non_local_runtime() {
    let host = SteerHost::default();
    host.seed_session("sess-remote", true, vec![user_event("sess-remote", 1, "working")]);
    host.remote.store(true, Ordering::SeqCst);
    let res = send_prompt_action(&host, "follow up").expect("send");
    assert!(!res.ok);
    assert!(res.message.is_some());
    assert!(host.steers.lock().expect("steers").is_empty());
    assert!(host.turns.lock().expect("turns").is_empty());
}
