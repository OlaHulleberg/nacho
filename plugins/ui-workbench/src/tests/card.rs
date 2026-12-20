use nacho_contracts::services;
use serde_json::{Value, json};

use super::{SERVICE, action, api, block_on, host, render};

#[test]
fn only_the_outer_drawer_fills_height_and_the_header_cannot_shrink() {
    let host = host();
    let surface =
        block_on(api::dispatch(&host, SERVICE, "render_ui", Value::Null)).expect("surface");
    let frame = &surface["root"];
    let card = &frame["children"][0];
    assert_eq!(frame["style"]["full_height"], true);
    assert_eq!(card["style"]["full_height"], false);
    assert_eq!(card["style"]["max_height_pct"], 100);
    assert_eq!(card["style"]["bg"], "card");
    assert_eq!(card["style"]["border"], Value::Null);
    assert_eq!(card["style"]["shadow"], Value::Null);
    check_header_and_scroll(card);
}

fn check_header_and_scroll(card: &Value) {
    assert_eq!(card["children"].as_array().map(Vec::len), Some(2));
    let header = &card["children"][0];
    assert!(header["style"]["height"].as_u64().is_some_and(|h| h > 0));
    assert!(header.to_string().contains("accent_soft"));
    assert!(header.to_string().contains("workbench-close"));
    let scroll = &card["children"][1];
    assert_eq!(scroll["id"], "drawer-scroll-changes");
    assert_eq!(scroll["style"]["full_height"], false);
    assert_eq!(scroll["style"]["flex_grow"], Value::Null);
    assert_eq!(scroll["style"]["height"], Value::Null);
    assert!(!scroll.to_string().contains("workbench-runtime"));
}

#[test]
fn local_runtime_only_appears_while_executing_commands() {
    let mut host = host();
    host.seed_studio(json!({"selected_session_id":"sess-3"}));
    host.respond(
        services::RUNTIMES,
        "list",
        json!({
            "default_runtime_id":"machine", "runtimes":[{
                "id":"machine", "service":"service.runtime.machine", "plugin_id":"machine",
                "icon":"laptop","label":"This machine","description":"Local runtime"
            }]
        }),
    );
    for (running, detail, visible) in [
        (false, "Running run_command...", false),
        (true, "Thinking...", false),
        (true, "Running read_file...", false),
        (true, "Running run_command...", true),
        (true, "Running command...", true),
        (true, "Running code_exec...", true),
        (true, "Thinking...", false),
    ] {
        host.respond(
            services::RUNTIMES,
            "turn_status",
            json!({
                "session_id":"sess-3","running":running,"detail":detail,"step":1
            }),
        );
        let tree = render(&host);
        assert_eq!(tree.contains("workbench-runtime"), visible, "{detail}");
        assert_eq!(tree.contains("This machine"), visible);
        assert_eq!(tree.contains("Running command"), visible);
    }
    host.store.lock().expect("store").insert(
        ("exec_stream".into(), "sess-3".into()),
        json!({"text":"compiling"}),
    );
    assert!(render(&host).contains("This machine"));
    host.respond(
        services::RUNTIMES,
        "turn_status",
        json!({
            "session_id":"sess-3","running":false,"step":1
        }),
    );
    assert!(!render(&host).contains("This machine"));
}

#[test]
fn live_sandbox_has_its_own_sleep_action_and_disappears_when_stopped() {
    let mut host = host();
    host.seed_studio(json!({"selected_session_id":"sess-3"}));
    host.respond(
        services::SANDBOXES,
        "compute_status",
        json!({
            "session_id":"sess-3","state":"awake","instance_size":"2 CPU · 4 GB","can_sleep":true
        }),
    );
    let tree = render(&host);
    super::assert_compute_summary(&tree, "Sandbox", "Awake", Some("2 CPU · 4 GB"));
    assert!(tree.contains("compute-sleep"));
    assert!(tree.contains("\"sandbox\":true"));
    let sleeping = json!({"session_id":"sess-3","state":"sleeping"});
    host.respond(services::SANDBOXES, "sleep_compute", sleeping.clone());
    let result = action(
        &host,
        "sleep_compute",
        json!({"session_id":"sess-3","sandbox":true}),
    );
    assert!(result.ok);
    assert_eq!(result.data["state"], "sleeping");
    host.respond(services::SANDBOXES, "compute_status", sleeping);
    let tree = render(&host);
    assert!(!tree.contains("Sandbox"));
    assert!(!tree.contains("compute-sleep"));
}

#[test]
fn registered_drawer_tabs_keep_their_slot_and_action() {
    let mut host = host();
    host.respond(
        "service.ui.shell",
        "list_extensions",
        json!({"drawer_tabs":[
            {"id":"logs","label":"Logs","icon":"terminal","slot":"drawer:logs"},
            {"id":"files","label":"Duplicate","icon":"folder","slot":"drawer:files"}
        ]}),
    );
    host.respond(
        "service.ui.shell",
        "render_slot",
        json!({"nodes":[{"type":"text","value":"Event log"}]}),
    );
    assert!(action(&host, "set_drawer", json!({"drawer":"logs"})).ok);
    let tree = render(&host);
    assert!(tree.contains("drawer-tab-logs"));
    assert!(tree.contains("terminal"));
    assert!(!tree.contains("Duplicate"));
    assert!(tree.contains("Event log"));
    assert!(!tree.contains("changes-collapse-toggle"));
}

#[test]
fn changes_opened_by_a_file_selection_collapse_on_the_first_click() {
    let host = host();
    host.seed_studio(json!({"drawer":"files"}));
    assert!(action(&host, "select_file", json!({"path":"src/main.rs"})).ok);
    assert!(action(&host, "set_drawer", json!({"drawer":"changes"})).ok);
    assert!(render(&host).contains("diff_view"));
    let toggle = action(&host, "toggle_changes", Value::Null);
    assert!(toggle.ok);
    assert_eq!(toggle.data["changes_expanded"], false);
    assert!(host.studio()["selected_file"].is_null());
    assert!(!render(&host).contains("change-src/main.rs"));
}
