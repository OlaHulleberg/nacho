use std::collections::VecDeque;
use std::sync::Mutex;
use nacho_contracts::{providers::ProviderStateRes, services};
use serde_json::{Value, json};
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{SHELL, UI_SERVICE};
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

#[tokio::test]
async fn mailbox_wake_keeps_seed_title() {
    let host = Mock::default();
    host.lock().unwrap().events["events"][1]["payload"]["content"] =
        json!("You have 1 unread message in your mailbox. Use read_mailbox when ready.");
    let trigger = crate::api::trigger(&serde_json::to_vec(&event(2)).unwrap()).unwrap();
    crate::api::automatic(&host, trigger).await.unwrap();
    assert!(host.lock().unwrap().calls.is_empty());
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
