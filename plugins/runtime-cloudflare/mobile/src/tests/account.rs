use super::Worker;
use nacho_contracts::llm::{PermissionMode, ReasoningEffort};
use serde_json::{Value, json};

const CHANGES: &str = "GET /sync/changes?after_rev=0";

fn thread(id: &str, updated: u64) -> Value {
    json!({
        "session_id": id, "runtime_id":"cloudflare", "title":id,
        "updated_at_ms":updated, "created_at_ms":1,
        "kind":"thread", "deleted":false, "archived":false, "rev":1
    })
}

#[tokio::test]
async fn lists_only_cloud_roots_and_forks_in_activity_order() {
    let worker = Worker::new().await;
    let mut fork = thread("fork", 10);
    fork["kind"] = json!("fork");
    fork["forked_from_seq"] = json!(12);
    fork["parent_session_id"] = json!("root");
    fork["archived"] = json!(true);
    fork["model_json"] = json!(json!({"provider_id":"acp_test","model":"preview"}).to_string());
    let mut rows = vec![thread("root", 3), fork, thread("ui", 4)];
    for (field, value) in [
        ("deleted", json!(true)),
        ("kind", json!("subagent")),
        ("runtime_id", json!("local")),
        ("parent_session_id", json!("root")),
    ] {
        let mut row = thread("hidden", 42);
        row[field] = value;
        rows.push(row);
    }
    let serve = async {
        worker
            .request(CHANGES)
            .await
            .json(json!({
                "threads":rows, "active_sessions":["root"],"config_items":[],"rev":2
            }))
            .await;
    };
    let (result, ()) = tokio::join!(worker.client.threads(), serve);
    let listed = result.unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].id, "fork");
    assert!(listed[0].archived && !listed[0].running);
    assert!(listed[1].running && !listed[1].archived);
    assert_eq!(listed[1].title, "root");
    let candidate = serde_json::from_value(json!({
        "provider":"acp:test","model":"preview","base_url":""
    }))
    .unwrap();
    assert_eq!(
        listed[0].model_index(std::slice::from_ref(&candidate)),
        Some(0)
    );
    assert_eq!(listed[1].model_index(&[candidate]), None);
}

fn item(key: &str, value: Value) -> Value {
    let collection = if key == "pinned_models" {
        "ui_prefs"
    } else {
        "providers"
    };
    json!({"collection":collection, "item_key":key,"value_json":value.to_string()})
}

async fn catalog(worker: &Worker, items: Vec<Value>, pool: Value) {
    let mut recent = thread("recent", 5);
    recent["model_json"] = json!(json!({"provider_id":"openai","model":"older"}).to_string());
    worker
        .request(CHANGES)
        .await
        .json(json!({
            "threads":[recent], "config_items": items, "active_sessions":[]
        }))
        .await;
    let request = worker.request("POST /pool/manage").await;
    assert_eq!(
        request.body,
        json!({
            "service":"service.acp_remote","method":"list","input":{"include_catalogs":true}
        })
    );
    if pool.is_null() {
        request
            .respond("503 Unavailable", "application/json", "{}")
            .await;
    } else {
        request.json(pool).await;
    }
}

#[test]
fn thread_selection_rejects_other_accounts_and_ambiguous_or_changed_routes() {
    let selection = serde_json::from_value(json!({
        "provider_id":"openai","model":"shared","account_id":"studio"
    }))
    .unwrap();
    let thread = crate::Thread {
        id: "t".into(),
        title: "Title".into(),
        archived: false,
        running: false,
        model: Some(selection),
    };
    let candidate: nacho_contracts::llm::ModelConfig = serde_json::from_value(json!({
        "model":"shared", "provider":"openai-compatible","account_id":"studio",
        "base_url":"https://api.openai.com/v1"
    }))
    .unwrap();
    let mut other = candidate.clone();
    other.account_id = None;
    assert_eq!(
        thread.model_index(&[other.clone(), candidate.clone()]),
        Some(1)
    );
    assert_eq!(thread.model_index(&[other]), None);
    assert_eq!(
        thread.model_index(&[candidate.clone(), candidate.clone()]),
        None
    );
    let mut changed = candidate;
    changed.base_url = Some("https://different.example/v1".into());
    assert_eq!(thread.model_index(&[changed]), None);
}

fn direct_items() -> Vec<Value> {
    vec![
        item(
            "active",
            json!({
                "provider_id":"openai", "account_id":"studio", "model":"fast",
                "permission_mode":"supervised", "reasoning_effort":"medium"
            }),
        ),
        item(
            "cfg:openai",
            json!({"api_key":"secret", "custom_model":"default-key"}),
        ),
        item(
            "acct:openai:studio",
            json!({"api_key":"other", "custom_model":"fast"}),
        ),
        item(
            "pinned_models",
            json!([
                "openai::fast",
                "openai::pin",
                "acp_lost::stale",
                "not-a-pin"
            ]),
        ),
    ]
}

#[tokio::test]
async fn direct_models_use_worker_protocol_account_and_permissions_without_disclosing_keys() {
    let worker = Worker::new().await;
    let mut items = direct_items();
    items.extend([
        item(
            "cfg:opencode-go",
            json!({"api_key":"key","custom_model":"special"}),
        ),
        item(
            "cfg:deepseek",
            json!({"api_key":"", "custom_model":"missing"}),
        ),
        item(
            "cfg:ollama",
            json!({"api_key":"local","custom_model":"not-on-worker"}),
        ),
        json!({"collection":"providers","item_key":"cfg:gemini","value_json":null}),
    ]);
    let (result, ()) = tokio::join!(worker.client.models(), catalog(&worker, items, Value::Null));
    let models = result.unwrap();
    let names: Vec<_> = models.iter().map(|m| m.model.as_str()).collect();
    assert_eq!(names[..4], ["fast", "pin", "older", "default-key"]);
    assert!(names.contains(&"gpt-4.1"));
    assert!(
        !names
            .iter()
            .any(|m| matches!(*m, "not-on-worker" | "stale" | "missing"))
    );
    let special = models.iter().find(|m| m.model == "special").unwrap();
    assert_eq!(models[0].reasoning_effort, Some(ReasoningEffort::Medium));
    assert_eq!(models[0].provider, "openai-compatible");
    assert_eq!(
        models[0].base_url.as_deref(),
        Some("https://api.openai.com/v1")
    );
    assert_eq!(models[1].account_id.as_deref(), Some("studio"));
    assert_eq!(models[3].account_id, None);
    assert_eq!(special.provider, "service.provider.opencode-go");
    assert!(
        models
            .iter()
            .all(|m| m.api_key.is_none() && m.permission_mode == Some(PermissionMode::Supervised))
    );
}

fn pool() -> Value {
    json!({
        "active_host_id":"boat", "idle_timeout_secs":300,
        "hosts":[{"id":"boat","plugin_id":"host","service":"service.boat","label":"Boat",
            "icon":"host","description":"Cloud","readiness":"ready"}],
        "auth_statuses":[{"harness_id":"ready","host_id":"boat","state":"signed_in"},
            {"harness_id":"wrong","host_id":"somewhere","state":"signed_in"}],
        "harnesses":[
            {"id":"ready","label":"Ready","command":"cli","auth":{},"models":["static"]},
            {"id":"wrong","label":"Wrong","command":"cli","auth":{}},
            {"id":"off","label":"Off","command":"cli","enabled":false},
            {"id":"plain","label":"Plain","command":"cli","models":["fixed"]},
            {"id":"fallback","label":"Fallback","command":"cli"},
            {"id":"loggedout","label":"Signed out","command":"cli","auth":{}}
        ],
        "catalogs":{"ready":{"models":[{"id":"discovered","label":"Model"},{"id":"second","label":"Other"}]}}
    })
}

#[tokio::test]
async fn acp_requires_ready_enabled_host_authenticated_harness_and_current_catalog() {
    let worker = Worker::new().await;
    let items = vec![
        item(
            "active",
            json!({"provider_id":"acp_ready","model":"second","reasoning_effort_value":"custom"}),
        ),
        item(
            "pinned_models",
            json!([
                "acp_ready::static",
                "acp_loggedout::missing",
                "acp_off::off"
            ]),
        ),
    ];
    let (result, ()) = tokio::join!(
        worker.client.models(),
        catalog(&worker, items.clone(), pool())
    );
    let models = result.unwrap();
    let names: Vec<_> = models.iter().map(|m| m.model.as_str()).collect();
    assert_eq!(names, ["second", "fallback", "fixed", "discovered"]);
    assert_eq!(models[0].provider, "acp:ready");
    assert_eq!(models[0].reasoning_effort_value.as_deref(), Some("custom"));
    assert_eq!(models[0].base_url.as_deref(), Some(""));
    let mut unavailable = pool();
    unavailable["hosts"][0]["enabled"] = json!(false);
    let (result, ()) = tokio::join!(worker.client.models(), catalog(&worker, items, unavailable));
    assert!(result.unwrap().is_empty());
}
