use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nacho_contracts::{providers::ProviderStateRes, services};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::time::timeout;

use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, SHELL, UI_SERVICE};
use crate::settings::{FIELD, Mode, Settings};
use crate::{api, models, sanitize};

#[cfg(feature = "native")]
mod lifecycle;

fn preset(id: &str, warm: bool, model: &str, priority: u16) -> Value {
    json!({
        "id":id,"label":format!("Group {id}"),"protocol":id,"default_base_url":"",
        "models":[format!("{id}-first"), model],"key_source":"not_required","fast_text_ready":warm,
        "fast_models":[{"model":model,"priority":priority}]
    })
}

fn state() -> ProviderStateRes {
    serde_json::from_value(json!({
        "providers":[preset("a",false,"a-fast",100), preset("b",true,"b-fast",10),
            preset("c",true,"c-fast",20),preset("d",false,"d-fast",40)],
        "active_provider_id":"a","active_model":"selected","ready":true
    }))
    .unwrap()
}

#[test]
fn auto_orders_by_warmth_then_best_priority_and_caps_distinct_providers() {
    let mut state = state();
    state.providers[1].models.push("better".into());
    state.providers[1].fast_models.push(
        serde_json::from_value(json!({
            "model":"better","priority":30
        }))
        .unwrap(),
    );
    let ranked = models::ranked(&state, &Settings::default());
    assert_eq!(
        ranked.iter().map(|c| c.model.as_str()).collect::<Vec<_>>(),
        ["better", "c-fast", "a-fast"]
    );
    state.providers[1].key_source = nacho_contracts::providers::KeySource::Missing;
    state.ready = false;
    let ranked = models::ranked(&state, &Settings::default());
    assert_eq!(ranked.len(), 2);
    assert_eq!(ranked[0].provider_id, "c");
}

#[test]
fn auto_prefers_codex_then_claude_even_when_opencode_is_active() {
    let deepseek = "opencode-go/deepseek-v4.1-flash-1017";
    let state = serde_json::from_value(json!({
        "providers":[
            preset("opencode", true, deepseek, 720),
            preset("claude", true, "claude-haiku-5-5", 800),
            preset("codex", true, "gpt-6-luna", 900)
        ],
        "active_provider_id":"opencode","active_model":"opencode-first","ready":true
    }))
    .unwrap();
    let ranked = models::ranked(&state, &Settings::default());
    assert_eq!(
        ranked.iter().map(|c| c.model.as_str()).collect::<Vec<_>>(),
        ["gpt-6-luna", "claude-haiku-5-5", deepseek]
    );
}

#[test]
fn auto_and_specific_skip_unlisted_fast_models() {
    let mut state = state();
    state.providers.retain(|p| p.id == "b");
    let provider = &mut state.providers[0];
    provider.models = vec!["general".into(), " group/fast ".into(), "group/slow".into()];
    provider.fast_models = serde_json::from_value(json!([
        {"model":"other/fast","priority":900},
        {"model":"group/fast  ","priority":700},
        {"model":"group/slow","priority":600}
    ]))
    .unwrap();
    assert_eq!(
        models::ranked(&state, &Settings::default())[0].model,
        "group/fast"
    );
    let choices = models::choices(&state);
    assert_eq!(
        choices.iter().map(|c| c.model.as_str()).collect::<Vec<_>>(),
        ["general", "group/fast", "group/slow"]
    );
    state.providers[0].models.truncate(1);
    assert_eq!(
        models::ranked(&state, &Settings::default())[0].model,
        "general"
    );
    let prefs = Settings {
        mode: Mode::Specific,
        selection: Some(choices[1].clone()),
        ..Settings::default()
    };
    assert!(models::ranked(&state, &prefs).is_empty());
}

#[test]
fn empty_or_blank_model_lists_fall_back_to_nonempty_fast_models() {
    let mut state = state();
    state.providers.retain(|p| p.id == "b");
    state.providers[0].fast_models = serde_json::from_value(json!([
        {"model":"   ","priority":900},
        {"model":" fallback ","priority":700}
    ]))
    .unwrap();
    for models in [vec![], vec!["  ".into()]] {
        state.providers[0].models = models;
        let choices = models::choices(&state);
        assert_eq!(choices.len(), 1);
        assert_eq!(choices[0].model, "fallback");
        assert_eq!(models::ranked(&state, &Settings::default()), choices);
    }
}

#[test]
fn generic_models_use_active_then_first() {
    let mut state = state();
    for p in &mut state.providers {
        p.fast_models.clear();
        p.fast_text_ready = true;
    }
    let ranked = models::ranked(&state, &Settings::default());
    assert_eq!(ranked[0].model, "selected");
    assert_eq!(ranked[1].model, "b-first");
}

#[test]
fn strips_reasoning_wrappers_markdown_and_prose() {
    for raw in [
        "<think>\nnot a title\n</think>\n## **Title: “Fix stale labels!”**\nWhy",
        "<analysis>private</analysis>\n- Thread: Fix stale labels.",
        "Sure, here's a title: 'Fix stale labels'",
        "Here is a concise title: Fix stale labels",
        "\n\n1. `Fix stale labels`",
        "```json\n{\"title\":\"Fix stale labels.\"}\n```",
        "{\"title\":\"<reasoning>plan</reasoning>Fix stale labels\"}",
    ] {
        assert_eq!(
            sanitize::clean(raw).as_deref(),
            Some("Fix stale labels"),
            "{raw}"
        );
    }
}

#[test]
fn bounds_output_and_rejects_invalid_responses() {
    for raw in [
        "",
        "  ",
        "#...!",
        "{\"title\":null}",
        "{}",
        "Title:",
        "Thread Title:",
        "123456",
        "Here is a title:",
        "null",
        "<think>unfinished",
        "<think>only</think>",
        "abcdefghijklmnopqrstuvwxyz0123456789xxxx",
    ] {
        assert!(sanitize::clean(raw).is_none(), "{raw}");
    }
    assert_eq!(
        sanitize::clean("A B C D E F G H I").unwrap(),
        "A B C D E F G H"
    );
    let clean = sanitize::clean("Réparer les libellés de conversation obsolètes").unwrap();
    assert_eq!(clean, "Réparer les libellés de conversation");
    assert!(clean.chars().count() < 40);
}

struct Fixture {
    activity: Value,
    delays: Vec<u64>,
    settings: Value,
    session: Value,
    providers: Value,
    events: Value,
    errors: VecDeque<&'static str>,
    calls: Vec<Value>,
    writes: Vec<Value>,
    section: Value,
}

impl Default for Fixture {
    fn default() -> Self {
        Self {
            activity: Value::Null,
            delays: vec![],
            settings: Value::Null,
            session: json!({"id":"s","title":"Original"}),
            providers: json!(state()),
            events: json!({"events":[
                {"session_id":"s","kind":"context_message","seq":1,"payload":{}},event(2),event(3)
            ]}),
            errors: VecDeque::new(),
            calls: vec![],
            writes: vec![],
            section: Value::Null,
        }
    }
}

fn event(seq: u64) -> Value {
    json!({"session_id":"s","kind":"user_message","seq":seq,"payload":{"content":format!("Message {seq}")}})
}

impl Fixture {
    fn handle(&mut self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") if input["key"] == "local" => {
                return Ok(json!({"value":self.activity}));
            }
            (services::STORAGE, "kv_compare_put") => {
                let ok = input["expected"] == self.activity;
                if ok {
                    self.activity = input["value"].clone();
                }
                return Ok(json!(ok));
            }
            (services::TIMER, "schedule" | "cancel") => {}
            (services::TIMER, "sleep") => self.delays.push(input["delay_ms"].as_u64().unwrap()),
            (services::STORAGE, "kv_get") => return Ok(json!({"value":self.settings})),
            (services::STORAGE, "kv_put") => self.settings = input["value"].clone(),
            (services::SESSION, "get_session") => return Ok(json!({"session":self.session})),
            (services::SESSION, "get_events") => return Ok(self.events.clone()),
            (services::SESSION, "set_title") => {
                let updated = (!input["only_if_not_manual"].as_bool().unwrap()
                    || self.session["title_source"] != "manual")
                    && input["expected_title"] == self.session["title"];
                self.writes.push(input.clone());
                if updated {
                    self.session["title"] = input["title"].clone();
                    self.session["title_source"] = input["source"].clone();
                }
                return Ok(json!({"updated":updated,"session":self.session}));
            }
            (services::PROVIDERS, "get_state") => return Ok(self.providers.clone()),
            (services::PROVIDERS, "resolve_model") => {
                return Ok(json!({
                    "config":{"provider":input["provider_id"],"model":input["model"]},
                    "provider_label":"Test","ready":true
                }));
            }
            (services::LLM, "complete") => {
                self.calls.push(input);
                if let Some(code) = self.errors.pop_front() {
                    return Err(HostError::new(code, ""));
                }
                return Ok(json!({"content":"Title: Fresh thread name."}));
            }
            (SHELL, "register_slot_provider") => {
                assert_eq!(input["service"], UI_SERVICE);
                assert_eq!(input["scoped_invalidation"], true);
            }
            (SHELL, "register_settings_section") => self.section = input,
            (SHELL, "unregister_plugin") => self.section = Value::Null,
            _ => panic!("unexpected {service}.{method}"),
        }
        Ok(Value::Null)
    }
}

type Mock = Mutex<Fixture>;

impl Host for Mock {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async move { self.lock().unwrap().handle(service, method, input) })
    }

    fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

async fn auto(host: &Mock, seq: u64) -> Result<Value, HostError> {
    let trigger = api::trigger(event(seq).to_string().as_bytes()).unwrap();
    api::automatic(host, trigger).await
}

#[tokio::test]
async fn only_first_user_message_in_seed_thread_changes_title() {
    let host = Mock::default();
    assert!(api::trigger(br#"{"kind":"assistant_message","session_id":"s","seq":1}"#).is_none());
    auto(&host, 3).await.unwrap();
    host.lock().unwrap().session["kind"] = json!("subagent");
    assert!(auto(&host, 2).await.is_err());
    host.lock().unwrap().session["kind"] = json!("thread");
    for source in ["manual", "auto", "seed"] {
        host.lock().unwrap().session["title_source"] = json!(source);
        auto(&host, 2).await.unwrap();
    }
    auto(&host, 2).await.unwrap();
    let f = host.lock().unwrap();
    assert_eq!(f.calls.len(), 1);
    assert_eq!(
        f.writes,
        [json!({
            "id":"s","title":"Fresh thread name","source":"auto",
            "only_if_not_manual":true,"expected_title":"Original"
        })]
    );
}

#[tokio::test]
async fn retries_transient_errors_twice_skips_quota_then_falls_back() {
    let host = Mock::default();
    host.lock().unwrap().errors = VecDeque::from(["timeout", "http_503", "network", "quota"]);
    auto(&host, 2).await.unwrap();
    let f = host.lock().unwrap();
    let attempts: Vec<_> = f
        .calls
        .iter()
        .map(|req| req["config"]["provider"].as_str().unwrap())
        .collect();
    assert_eq!(attempts, ["c", "c", "c", "b", "a"]);
    assert_eq!(f.delays, [250, 750]);
    assert_eq!(f.activity["sequence"], 1);
}

#[tokio::test]
async fn permanent_errors_skip_retries_and_stop_at_three() {
    let host = Mock::default();
    host.lock().unwrap().errors = VecDeque::from(["http_401", "quota_429", "permission_denied"]);
    assert!(auto(&host, 2).await.is_err());
    let f = host.lock().unwrap();
    assert_eq!(f.calls.len(), 3);
    assert!(f.writes.is_empty());
}

async fn action(host: &Mock, action: &str, payload: Value) {
    let input = json!({"surface_id":"test","plugin_id":ID,"service":UI_SERVICE,"action_id":action,"payload":payload});
    api::dispatch(host, UI_SERVICE, "ui_action", input)
        .await
        .unwrap();
}

async fn render(host: &Mock) -> String {
    let page = api::dispatch(host, UI_SERVICE, "render_ui", Value::Null)
        .await
        .unwrap();
    serde_json::from_value::<nacho_contracts::ui::UiSurface>(page.clone()).unwrap();
    page.to_string()
}

#[tokio::test]
async fn settings_use_connected_choices_and_persist_instructions() {
    let host = Mock::default();
    let page = render(&host).await;
    assert!(page.contains("Auto (fastest connected)") && page.contains("Using Group c · c-fast"));
    action(&host, "set_mode", json!("specific")).await;
    assert!(render(&host).await.contains("Choose a model"));
    assert!(auto(&host, 2).await.is_err());
    action(
        &host,
        "set_model",
        json!({"provider_id":"b","model":"b-first"}),
    )
    .await;
    action(
        &host,
        "save_instructions",
        json!({"fields":{FIELD:"  Use verbs  "}}),
    )
    .await;
    let page = render(&host).await;
    assert!(page.contains("Group b · b-first") && page.contains("Use verbs"));
    host.lock().unwrap().errors.push_back("http_403");
    assert!(auto(&host, 2).await.is_err());
    let f = host.lock().unwrap();
    assert_eq!(f.calls.len(), 1);
    assert_eq!(f.calls[0]["config"]["model"], "b-first");
    assert!(
        f.calls[0]["messages"][0]["content"]
            .as_str()
            .unwrap()
            .ends_with("\n\nUse verbs")
    );
}

#[tokio::test]
async fn off_stops_automatic_calls_but_explicit_regeneration_uses_first_message() {
    let host = Mock::default();
    action(&host, "set_mode", json!("off")).await;
    assert!(render(&host).await.contains("You can still regenerate"));
    auto(&host, 2).await.unwrap();
    host.lock().unwrap().session["title_source"] = json!("manual");
    api::dispatch(
        &host,
        services::THREAD_TITLES,
        "regenerate",
        json!({"session_id":"s"}),
    )
    .await
    .unwrap();
    let f = host.lock().unwrap();
    assert_eq!(f.calls.len(), 1);
    assert_eq!(f.calls[0]["messages"][1]["content"], "Message 2");
    assert_eq!(f.writes[0]["only_if_not_manual"], false);
    assert_eq!(f.writes[0]["expected_title"], "Original");
    assert_eq!(f.session["title_source"], "auto");
}

#[tokio::test]
async fn no_connected_provider_is_quiet() {
    let host = Mock::default();
    host.lock().unwrap().providers = Value::Null;
    assert!(
        render(&host)
            .await
            .contains("Waiting for a connected model")
    );
    assert!(auto(&host, 2).await.is_err());
    assert!(host.lock().unwrap().calls.is_empty());
}

#[tokio::test]
async fn replay_does_not_schedule_naming_but_live_and_explicit_requests_work() {
    let host = Mock::default();
    let mut replay = event(2);
    replay["replayed"] = json!(true);
    assert!(api::trigger(replay.to_string().as_bytes()).is_none());
    assert!(host.lock().unwrap().calls.is_empty());
    auto(&host, 2).await.unwrap();
    assert_eq!(host.lock().unwrap().calls.len(), 1);
    api::dispatch(&host, services::THREAD_TITLES, "regenerate", replay)
        .await
        .unwrap();
    assert_eq!(host.lock().unwrap().calls.len(), 2);
}

#[tokio::test]
async fn title_request_generates_from_supplied_prompt_immediately() {
    let host = Mock::default();
    let request =
        api::parse_request(br#"{"session_id":"s","content":"Explain the cloud title flow"}"#)
            .expect("title request");
    api::request(&host, request).await.unwrap();
    let f = host.lock().unwrap();
    assert_eq!(f.calls.len(), 1);
    assert_eq!(
        f.calls[0]["messages"][1]["content"],
        "Explain the cloud title flow"
    );
    assert_eq!(
        f.writes,
        [json!({
            "id":"s","title":"Fresh thread name","source":"auto",
            "only_if_not_manual":true,"expected_title":"Original"
        })]
    );
    assert_eq!(f.session["title_source"], "auto");
}

#[tokio::test]
async fn empty_first_message_falls_back_to_seed_title() {
    let host = Mock::default();
    {
        let mut f = host.lock().unwrap();
        f.session = json!({"id":"s","title":"Image: shot.png"});
        f.events = json!({"events":[{
            "session_id":"s","kind":"user_message","seq":1,
            "payload":{"content":"  ","images":[{"name":"shot.png"}]}
        }]});
    }
    auto(&host, 1).await.unwrap();
    let f = host.lock().unwrap();
    assert_eq!(f.calls.len(), 1);
    assert_eq!(f.calls[0]["messages"][1]["content"], "Image: shot.png");
    assert_eq!(f.session["title"], "Fresh thread name");
}

struct GatedHost {
    inner: Mock,
    gate_events: AtomicBool,
    entered: Notify,
    release: Notify,
}

impl Default for GatedHost {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Fixture::default()),
            gate_events: AtomicBool::new(false),
            entered: Notify::new(),
            release: Notify::new(),
        }
    }
}

impl Host for GatedHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async move {
            if service == services::SESSION
                && method == "get_events"
                && self.gate_events.load(Ordering::Acquire)
            {
                self.entered.notify_one();
                self.release.notified().await;
            }
            self.inner.lock().unwrap().handle(service, method, input)
        })
    }

    fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn stale_first_message_event_cannot_generate_a_second_title() {
    let host = Arc::new(GatedHost::default());
    host.gate_events.store(true, Ordering::Release);
    let event_host = Arc::clone(&host);
    let pending = tokio::spawn(async move {
        let trigger = api::trigger(event(2).to_string().as_bytes()).expect("trigger");
        api::automatic(event_host.as_ref(), trigger).await
    });
    timeout(Duration::from_secs(3), host.entered.notified())
        .await
        .expect("automatic trigger reads the first message");
    let request = api::parse_request(br#"{"session_id":"s","content":"Immediate title"}"#)
        .expect("title request");
    api::request(host.as_ref(), request).await.unwrap();
    assert_eq!(host.inner.lock().unwrap().calls.len(), 1);
    host.release.notify_one();
    let result = timeout(Duration::from_secs(3), pending)
        .await
        .expect("stale trigger finishes")
        .unwrap()
        .unwrap();
    assert!(result.is_null());
    let f = host.inner.lock().unwrap();
    assert_eq!(f.calls.len(), 1);
    assert_eq!(f.session["title"], "Fresh thread name");
    assert_eq!(f.session["title_source"], "auto");
    assert_eq!(f.activity["sessions"], json!({}));
}
