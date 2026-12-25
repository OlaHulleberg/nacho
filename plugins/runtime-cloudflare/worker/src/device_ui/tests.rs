use super::index::{Index, Page};
use futures_util::FutureExt;
use nacho_contracts::{
    services, topics,
    ui::{UiActionRes, UiSnapshot, UiUpdateRes},
};
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

mod history;
mod recovery;

pub(super) fn page() -> Page {
    let mut data = json!({
        "rev":3,"threads":[
            {"id":"a","title":"First on cloud","model_json":"{\"model\":\"vision\"}","project_id":"work"},
            {"id":"b","title":"Second on cloud"},
            {"id":"child","title":"Hidden","parent_session_id":"a"},
            {"id":"ui","title":"Reserved"},
            {"id":"../bad","title":"Invalid"}
        ],
        "running":["a","bad"],"pending":[{"root_session_id":"child","revision":1}]
    });
    for row in data["threads"].as_array_mut().unwrap() {
        row["kind"] = json!("thread");
        row["forked_from_seq"] = Value::Null;
        row.as_object_mut()
            .unwrap()
            .entry("parent_session_id")
            .or_insert(Value::Null);
    }
    serde_json::from_value(data).unwrap()
}

#[test]
fn restricts_forwarding_to_current_cloud_roots() {
    let mut index = Index::default();
    assert!(index.apply(page()));
    assert_eq!(index.sessions().sessions.len(), 2);
    for id in [
        "bad",
        "ui",
        "child",
        "device-ui/device",
        "../bad",
        "a?",
        "sandbox-pool",
        "account-v1",
    ] {
        assert!(index.require(id).is_err());
    }
    assert_eq!(index.value("project_sessions", "a").unwrap(), "work");
    assert_eq!(index.value("thread_model", "a").unwrap()["model"], "vision");
    assert_eq!(index.list("loop_status", "").unwrap().entries.len(), 1);
    assert!(index.pending.is_empty());
}

#[test]
fn invalidates_only_changed_drafts_and_removed_roots() {
    let mut index = Index::default();
    index.apply(page());
    let draft = |id: &str, text: &str| json!({"session_id":id,"seq":1,"loop_stream":text});
    assert_eq!(
        index.replace_live(draft("a", "one")).unwrap().0,
        topics::UI_UPDATED
    );
    assert!(index.replace_live(draft("a", "one")).is_none());
    assert!(index.value("loop_stream", "b").is_none());
    let change = index.replace_live(draft("a", "one more")).unwrap();
    assert_eq!(change.0, topics::AGENT_DELTA);
    assert_eq!(change.1["text"], "one more");
    assert_eq!(
        index.replace_live(draft("b", "new")).unwrap().0,
        topics::UI_UPDATED
    );
    let mut empty = page();
    empty.rev += 1;
    empty.threads = Some(Vec::new());
    assert!(index.apply(empty));
    assert!(index.require("a").is_err());
}

#[test]
fn decision_target_is_unique_and_bound_to_the_original_session() {
    let mut index = Index::default();
    let record = |id: &str| nacho_contracts::storage::KvEntry {
        key: format!("{id}/ask"),
        value: json!({"root_session_id":id, "decision":{"id":"ask","request":{"session_id":id}}}),
    };
    index.decisions.insert("a".into(), vec![record("a")]);
    let mut req: nacho_contracts::runtime::RuntimeDecisionActionReq =
        serde_json::from_value(json!({
            "decision_id":"ask","root_session_id":"a","session_id":"a","runtime_id":"cloudflare",
            "action_id":"resolve","payload":{"request_id":"ask","action_id":"accept"}
        }))
        .unwrap();
    assert!(index.matches_decision(&req));
    for field in ["id", "request_id"] {
        req.payload[field] = json!("other");
        assert!(!index.matches_decision(&req));
        req.payload[field] = json!("ask");
    }
    req.action_id = "submit_text:other".into();
    assert!(!index.matches_decision(&req));
    req.action_id = "submit_text:ask".into();
    req.payload = json!({"text":"hello"});
    assert!(index.matches_decision(&req));
    req.session_id = Some("b".into());
    assert!(!index.matches_decision(&req));
    req.session_id = Some("a".into());
    index.decisions.insert("b".into(), vec![record("b")]);
    assert!(!index.matches_decision(&req));
}

#[derive(Default)]
struct Fixture {
    index: Index,
    history: Option<Mutex<history::Transcript>>,
    kv: Mutex<BTreeMap<(String, String), Value>>,
}

impl Fixture {
    fn storage(&self, method: &str, input: Value) -> Result<Payload, KernelError> {
        let ns = input["namespace"].as_str().unwrap_or_default();
        let key = input["key"].as_str().unwrap_or_default();
        let mut data = self.kv.lock().unwrap();
        let pair = (ns.to_owned(), key.to_owned());
        match method {
            "kv_put" => {
                data.insert(pair, input["value"].clone());
                Payload::json(&Value::Null)
            }
            "kv_delete" => {
                data.remove(&pair);
                Payload::json(&Value::Null)
            }
            "kv_get" => {
                let value = data
                    .get(&pair)
                    .cloned()
                    .or_else(|| self.index.value(ns, key));
                Payload::json(&json!({"value":value}))
            }
            "kv_list" => {
                if let Some(items) = self.index.list(ns, "") {
                    return Payload::json(&items);
                }
                let items: Vec<_> = data
                    .iter()
                    .filter(|((namespace, _), _)| namespace == ns)
                    .map(|((_, key), value)| json!({"key":key,"value":value}))
                    .collect();
                Payload::json(&json!({"entries":items}))
            }
            _ => Err(KernelError::plugin("unknown", method)),
        }
    }
}

impl PluginInstance for Fixture {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.device-ui".into(),
            version: "1".into(),
            provides: [services::STORAGE, services::SESSION, services::LOOP]
                .map(str::to_owned)
                .to_vec(),
            requires: Vec::new(),
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            for name in self.describe().provides {
                ctx.provide_service(name)?;
            }
            Ok(())
        })
    }

    fn invoke_service_with_caller<'a>(
        &'a self,
        caller: &'a nacho_kernel::Caller,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            match (service, method) {
                (services::STORAGE, "log_tail") | (services::SESSION, "get_events")
                    if let Some(trace) = &self.history =>
                {
                    trace
                        .lock()
                        .unwrap()
                        .read(&self.index, caller.plugin_id(), method, input)
                }
                (services::STORAGE, _) => self.storage(method, input.parse_json()?),
                (services::SESSION, "list_sessions") => Payload::json(&self.index.sessions()),
                (services::SESSION, "get_events") => {
                    let body: Value = input.parse_json()?;
                    let id = body["session_id"].as_str().unwrap();
                    self.index.require(id)?;
                    Payload::json(
                        &json!({"events":[{"seq":1,"session_id":id,"kind":"user_message",
                        "payload":{"content":format!("Only in thread {id}")}}]}),
                    )
                }
                (services::LOOP, "turn_status") => {
                    let body: Value = input.parse_json()?;
                    let id = &body["session_id"];
                    Payload::json(&json!({"session_id":id,"running":id=="a","step":1}))
                }
                _ => Err(KernelError::plugin("unknown", method)),
            }
        })
    }
}

async fn call<T: DeserializeOwned>(kernel: &Kernel, method: &str, body: Value) -> T {
    kernel
        .call_service(services::UI, method, Payload::json(&body).unwrap())
        .await
        .unwrap()
        .parse_json()
        .unwrap()
}

async fn mounted(fixture: Arc<Fixture>) -> Kernel {
    let kernel = Kernel::new();
    let plugins: Vec<Arc<dyn PluginInstance>> = vec![
        fixture,
        Arc::new(nacho_ui_registry::UiRegistryNativePlugin::new()),
        Arc::new(nacho_ui_theme_obsidian::ThemeObsidianNativePlugin::new()),
        Arc::new(nacho_ui_shell::ShellNativePlugin::new()),
        Arc::new(nacho_ui_sidebar::SidebarNativePlugin::new()),
        Arc::new(nacho_ui_conversation::ConversationNativePlugin::new()),
    ];
    for plugin in plugins {
        kernel
            .register_plugin(plugin, Payload::empty())
            .await
            .unwrap();
    }
    kernel
}

fn assert_unselected(initial: &UiSnapshot) {
    assert!(initial.surfaces.is_empty());
    assert_ne!(initial.theme, Default::default());
    let root = json!(initial.root).to_string();
    assert!(root.contains("First on cloud") && root.contains("Second on cloud"));
    assert!(!root.contains("Hidden") && !root.contains("Only in thread"));
}

async fn plugin_flow() {
    let mut fixture = Fixture::default();
    fixture.index.apply(page());
    let kernel = mounted(Arc::new(fixture)).await;
    let initial: UiSnapshot =
        call(&kernel, "get_snapshot", json!({"include_surfaces":false})).await;
    assert_unselected(&initial);
    let mut version = initial.version;
    for (id, other) in [("a", "b"), ("b", "a")] {
        let action:UiActionRes=call(&kernel,"dispatch_action",json!({
            "service":"service.ui.shell","surface_id":"","plugin_id":"nacho.ui.shell","action_id":"select_session",
            "payload":{"session_id":id}
        })).await;
        assert!(action.ok);
        let update: UiUpdateRes = call(
            &kernel,
            "get_update",
            json!({"since_version":version,"include_surfaces":false}),
        )
        .await;
        let UiUpdateRes::Snapshot { snapshot } = update else {
            panic!("selection must replace the window")
        };
        let root = json!(snapshot.root).to_string();
        assert!(root.contains(&format!("Only in thread {id}")));
        assert!(!root.contains(&format!("Only in thread {other}")));
        assert!(snapshot.version > version);
        version = snapshot.version;
    }
    let unchanged: UiUpdateRes = call(
        &kernel,
        "get_update",
        json!({"since_version":version,"include_surfaces":false}),
    )
    .await;
    assert_eq!(unchanged, UiUpdateRes::Unchanged { version });
}

#[test]
fn actual_plugin_window_switches_sessions_without_surface_reconstruction() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            plugin_flow().now_or_never().unwrap();
        })
        .unwrap()
        .join()
        .unwrap();
}
