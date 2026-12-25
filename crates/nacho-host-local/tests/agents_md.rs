#![allow(clippy::unwrap_used)]

use nacho_agents_md::AgentsMd;
use nacho_contracts::{services, topics};
use nacho_host_local::SqliteStoragePlugin;
use nacho_kernel::{Kernel, Payload};
use serde_json::{Value, json};
use std::sync::Arc;

const UI: &str = "service.ui.agents_md";
const ID: &str = "nacho.agents-md";

async fn call(k: &Kernel, service: &str, method: &str, value: Value) -> Value {
    k.call_service(service, method, Payload::json(&value).unwrap())
        .await
        .unwrap()
        .parse_json()
        .unwrap()
}

async fn prompt(k: &Kernel) -> Value {
    let input = json!({"session_id":"s","base":"base","sections":[{"id":"existing","priority":1,"content":"first"}]});
    k.emit(topics::AGENT_SYSTEM_PROMPT, Payload::json(&input).unwrap())
        .await
        .unwrap()
        .parse_json()
        .unwrap()
}

async fn save(k: &Kernel, text: &str) {
    let surface = call(k, UI, "render_ui", json!({})).await;
    let nodes = &surface["root"]["children"];
    assert_eq!(nodes[2]["type"], "text_area");
    assert_eq!(nodes[3]["field_ids"][0], nodes[2]["field_id"]);
    let input = json!({"surface_id":surface["id"],"service":UI,"plugin_id":ID,"action_id":nodes[3]["action_id"],
        "payload":{"fields":{(nodes[2]["field_id"].as_str().unwrap()):text}}});
    assert_eq!(call(k, UI, "ui_action", input).await["ok"], true);
    let key = json!({"namespace":"agents_md","key":"document"});
    assert_eq!(
        call(k, services::STORAGE, "kv_get", key).await["value"],
        text
    );
    let updated = call(k, UI, "render_ui", json!({})).await;
    assert_eq!(updated["root"]["children"][2]["value"], text);
}

#[tokio::test]
async fn settings_and_prompt_follow_storage_and_plugin_lifecycle() {
    let k = Kernel::new();
    k.register_plugin(
        Arc::new(SqliteStoragePlugin::in_memory().unwrap()),
        Payload::empty(),
    )
    .await
    .unwrap();
    k.register_plugin(
        Arc::new(nacho_ui_registry::UiRegistryNativePlugin::new()),
        Payload::empty(),
    )
    .await
    .unwrap();
    k.register_plugin(
        Arc::new(nacho_ui_shell::ShellNativePlugin::new()),
        Payload::empty(),
    )
    .await
    .unwrap();
    let initial = prompt(&k).await;
    k.register_plugin(Arc::new(AgentsMd::default()), Payload::empty())
        .await
        .unwrap();
    assert_eq!(prompt(&k).await, initial);
    let extensions = call(&k, "service.ui.shell", "list_extensions", json!({})).await;
    assert!(
        extensions["settings_sections"]
            .as_array()
            .unwrap()
            .iter()
            .any(|section| section["plugin_id"] == ID && section["slot"] == "settings:agents-md")
    );
    let text = "# Instructions\n\n    preserve indentation\n";
    save(&k, text).await;
    let updated = prompt(&k).await;
    assert_eq!(updated["sections"][0], initial["sections"][0]);
    assert_eq!(updated["sections"][1]["content"], text);
    k.disable(ID).await.unwrap();
    assert_eq!(prompt(&k).await, initial);
    k.enable(ID).await.unwrap();
    assert_eq!(prompt(&k).await, updated);
    save(&k, "").await;
    assert_eq!(prompt(&k).await, initial);
}
