use nacho_contracts::services;
use serde_json::{Value, json};

use super::{FakeHost, action, host, render};

fn preset(id: &str, icon: &str) -> Value {
    json!({
        "id":id, "label":id, "icon":icon, "service":services::ACP_REMOTE,
        "protocol":format!("harness:{id}"), "default_base_url":"","models":["fast"],"key_source":"not_required"
    })
}

fn with_providers() -> FakeHost {
    let mut host = host();
    host.seed_studio(json!({"selected_session_id":"sess-1"}));
    host.respond(services::PROVIDERS, "get_state", json!({
        "providers":[preset("one","first-logo"), preset("two","second-logo"), preset("unrelated","other-logo")],
        "active_provider_id":"unrelated","active_model":"fast","ready":true
    }));
    host.respond(
        services::ORCHESTRATION,
        "list_tasks",
        json!({"tasks":[{
            "parent_session_id":"sess-1","child_session_id":"sess-2","task_id":"task-a",
            "task":"Check results","title":"Check results","provider_id":"one","role":"review",
            "work_state":"working","depth":1,"created_seq":1,"updated_seq":2
        }]}),
    );
    host.respond(
        services::ORCHESTRATION,
        "list_task_views",
        json!({"tasks":[{
            "task_id":"task-a","parent_session_id":"sess-1","child_session_id":"sess-2",
            "title":"Check results","provider_id":"one","model":"fast",
            "work_state":"working","revision":2
        }]}),
    );
    host
}

fn row<'a>(tree: &'a Value, id: &str) -> Option<&'a Value> {
    if tree["id"] == id {
        return Some(tree);
    }
    tree["children"]
        .as_array()?
        .iter()
        .find_map(|child| row(child, id))
}

fn assert_icon(host: &FakeHost, id: &str, icon: &str) {
    let surface: Value = serde_json::from_str(&render(host)).unwrap_or_default();
    let row = row(&surface["root"], id)
        .map(Value::to_string)
        .unwrap_or_default();
    assert!(row.contains(icon), "expected {icon} on {id}");
    assert!(!row.contains("other-logo"));
}

#[test]
fn visible_lineage_uses_task_assignment_or_child_checkpoint_and_never_global_selection() {
    let mut host = with_providers();
    host.respond(
        services::SESSION,
        "get_checkpoint",
        json!({
            "checkpoint":{"model_config":{"provider":"harness:two","model":"fast"}}
        }),
    );
    assert_icon(&host, "lineage-sess-2", "first-logo");
    assert!(
        !host
            .calls
            .lock()
            .expect("calls")
            .iter()
            .any(|m| m.ends_with("get_checkpoint"))
    );
    assert!(action(&host, "toggle_previous_agents", Value::Null).ok);
    assert_icon(&host, "lineage-sess-4", "second-logo");
    host.respond(services::PROVIDERS, "get_state", Value::Null);
    assert_icon(&host, "lineage-sess-2", "bot");
    assert_icon(&host, "lineage-sess-4", "bot");
}

#[test]
fn agent_details_and_swarm_use_their_individual_icons_and_keep_controls() {
    let mut host = with_providers();
    host.respond(
        services::SWARM,
        "read",
        json!({
            "board":{"board_id":"board-a","title":"Investigation","coordinator_session_id":"sess-1",
                "next_seq":1, "members":[{
                    "name":"worker","session_id":"sess-4","is_coordinator":false,"added_by":"lead",
                    "state":"working","provider_id":"two","brief":"Test","last_read_seq":0
                }]
            }, "messages":[]
        }),
    );
    assert!(render(&host).contains("Lineage · 2 running"));
    assert_icon(&host, "lineage-sess-4", "second-logo");
    assert!(action(&host, "set_drawer", json!({"drawer":"agents"})).ok);
    assert_icon(&host, "lineage-sess-2", "first-logo");
    assert_icon(&host, "swarm-member-worker", "second-logo");
    let tree = render(&host);
    for control in [
        "Agents 2",
        "cancel-task-a",
        "swarm-kill-worker",
        "swarm-post-send",
        "select_session",
    ] {
        assert!(tree.contains(control), "missing {control}");
    }
}
