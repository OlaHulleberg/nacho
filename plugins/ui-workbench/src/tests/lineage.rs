use nacho_contracts::services;
use serde_json::{Value, json};

use super::{FakeHost, action, host, render};
use crate::clock;

fn preset(id: &str, icon: &str) -> Value {
    json!({
        "id": id,
        "label": id,
        "icon": icon,
        "service": services::ACP_REMOTE,
        "protocol": format!("harness:{id}"),
        "default_base_url": "",
        "models": ["fast"],
        "key_source": "not_required"
    })
}

fn running_task_view(started_at_ms: u64) -> Value {
    json!({
        "task_id": "task-live",
        "parent_session_id": "sess-1",
        "child_session_id": "sess-2",
        "title": "Investigate workspace sync",
        "work_state": "working",
        "provider_id": "one",
        "model": "fast",
        "started_at_ms": started_at_ms,
        "revision": 4
    })
}

fn host_with_task(started_at_ms: u64) -> FakeHost {
    let mut host = host();
    host.seed_studio(json!({
        "selected_session_id": "sess-1",
        "drawer": "changes"
    }));
    host.respond(
        services::PROVIDERS,
        "get_state",
        json!({
            "providers": [preset("one", "first-logo")],
            "active_provider_id": "one",
            "active_model": "fast",
            "ready": true
        }),
    );
    host.respond(
        services::ORCHESTRATION,
        "list_task_views",
        json!({ "tasks": [running_task_view(started_at_ms)] }),
    );
    host
}

fn find_node<'a>(value: &'a Value, id: &str) -> Option<&'a Value> {
    if value.get("id").and_then(Value::as_str) == Some(id) {
        return Some(value);
    }
    match value {
        Value::Object(map) => map.values().find_map(|child| find_node(child, id)),
        Value::Array(items) => items.iter().find_map(|item| find_node(item, id)),
        _ => None,
    }
}

#[test]
fn lineage_header_shows_running_rows_with_icon_duration_and_cancel() {
    let started = clock::now_ms().saturating_sub(11 * 60 * 1000 + 39 * 1000);
    let host = host_with_task(started);
    let tree = render(&host);
    for needle in [
        "Lineage · 1 running",
        "Investigate workspace sync",
        "first-logo",
        "11m",
        "#3B82F6",
        "cancel-task-live",
        "lineage-sess-2",
        "lineage-collapse-toggle",
        "select_session",
    ] {
        assert!(tree.contains(needle), "missing {needle}");
    }
    assert!(
        host.calls
            .lock()
            .expect("calls")
            .iter()
            .any(|call| call == "service.orchestration.list_task_views")
    );
}

#[test]
fn previous_agents_row_shows_count_and_expands() {
    let host = host();
    host.seed_studio(json!({
        "selected_session_id": "sess-1",
        "drawer": "changes"
    }));
    let collapsed = render(&host);
    let surface: Value = serde_json::from_str(&collapsed).unwrap_or_default();
    let toggle = find_node(&surface["root"], "previous-agents-toggle").expect("previous toggle");
    assert!(toggle.to_string().contains("Previous agents"));
    assert!(toggle.to_string().contains("\"value\":\"1\""));
    assert!(toggle.to_string().contains("chevron-right"));
    assert!(!collapsed.contains("Finished worker"));

    let expanded = action(&host, "toggle_previous_agents", Value::Null);
    assert!(expanded.ok);
    let open = render(&host);
    assert!(open.contains("Finished worker"));
    let open_surface: Value = serde_json::from_str(&open).unwrap_or_default();
    let open_toggle =
        find_node(&open_surface["root"], "previous-agents-toggle").expect("open toggle");
    assert!(open_toggle.to_string().contains("chevron-down"));
}

#[test]
fn selected_previous_agent_keeps_highlight_and_copy_action() {
    let host = host();
    host.seed_studio(json!({
        "selected_session_id": "sess-4",
        "drawer": "changes"
    }));
    let tree = render(&host);
    assert!(tree.contains("lineage-sess-4"));
    assert!(tree.contains("Finished worker"));
    let surface: Value = serde_json::from_str(&tree).unwrap_or_default();
    let row = find_node(&surface["root"], "lineage-sess-4").expect("selected row");
    assert_eq!(row["active"], json!(true));
    assert_eq!(row["style"]["bg"], json!("accent_soft"));
    assert!(row["context_menu"].to_string().contains("Copy thread ID"));
}

#[test]
fn lineage_collapse_toggle_hides_running_rows_but_keeps_header() {
    let host = host_with_task(clock::now_ms().saturating_sub(42_000));
    let expanded = render(&host);
    assert!(expanded.contains("Investigate workspace sync"));
    let toggled = action(&host, "toggle_lineage", Value::Null);
    assert!(toggled.ok);
    assert_eq!(toggled.data["lineage_collapsed"], json!(true));
    let collapsed = render(&host);
    assert!(collapsed.contains("Lineage · 1 running"));
    assert!(collapsed.contains("lineage-collapse-toggle"));
    assert!(!collapsed.contains("Investigate workspace sync"));
    let reopened = action(&host, "toggle_lineage", Value::Null);
    assert_eq!(reopened.data["lineage_collapsed"], json!(false));
}

#[test]
fn lineage_degrades_when_orchestration_is_disabled() {
    let host = host();
    host.seed_studio(json!({
        "selected_session_id": "sess-1",
        "drawer": "changes"
    }));
    let tree = render(&host);
    assert!(tree.contains("Lineage · 1 running"));
    assert!(tree.contains("Running worker"));
    assert!(action(&host, "set_drawer", json!({ "drawer": "agents" })).ok);
    let agents = render(&host);
    assert!(agents.contains("Lineage · 1 running"));
    assert!(agents.contains("Running worker"));
}
