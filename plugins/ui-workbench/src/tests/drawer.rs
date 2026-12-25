use serde_json::{Value, json};

use super::{action, block_on, host, render};
use crate::state;

#[test]
fn stale_actions_cannot_reopen_the_drawer_or_cross_threads() {
    let host = host();
    host.seed_studio(json!({"drawer":"files","selected_session_id":"sess-1"}));
    let stale = block_on(state::load(&host)).expect("studio");
    let closed = json!({"drawer":"closed","selected_session_id":"sess-1"});
    host.seed_studio(closed.clone());
    assert!(
        !block_on(state::save(
            &host,
            stale,
            json!({"selected_file":"notes.md"})
        ))
        .expect("compare")
    );
    let payload = json!({"drawer":"agents","session_id":"sess-1"});
    assert!(!action(&host, "set_drawer", payload.clone()).ok);
    assert!(!render(&host).contains("workbench-frame"));
    assert_eq!(host.studio(), closed);
    for session in [Value::Null, json!("sess-2")] {
        host.seed_studio(json!({"drawer":"changes","selected_session_id":session}));
        assert!(!action(&host, "set_drawer", payload.clone()).ok);
        assert_eq!(host.studio()["drawer"], "changes");
    }
}

fn page(host: &super::FakeHost, viewport: &str) -> Value {
    let request = json!({"client_context":{"viewport":viewport, "form_factor":"desktop"}});
    block_on(crate::api::dispatch(
        host,
        crate::manifest::SERVICE,
        "render_ui",
        request,
    ))
    .unwrap_or_default()["root"]
        .take()
}

fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
    if node["id"] == id {
        return Some(node);
    }
    node["children"]
        .as_array()?
        .iter()
        .find_map(|node| find(node, id))
}

fn invoke(host: &super::FakeHost, root: &Value, id: &str) -> bool {
    let node = find(root, id).unwrap_or(&Value::Null);
    action(
        host,
        node["action_id"].as_str().unwrap_or_default(),
        node["payload"].clone(),
    )
    .ok
}

#[test]
fn lineage_rows_shrink_the_title_without_wrapping_controls() {
    let mut host = host();
    host.seed_studio(json!({"drawer":"changes","selected_session_id":"sess-1"}));
    host.responses.insert(
        "service.orchestration.list_task_views".into(),
        json!({"tasks":[{
            "task_id":"running", "parent_session_id":"sess-1", "child_session_id":"sess-2",
            "title":"Bug hunt: saves, co-op, crafting", "work_state":"working", "started_at_ms":1
        }]}),
    );
    assert!(action(&host, "toggle_previous_agents", json!({})).ok);
    let root = page(&host, "wide");
    for id in ["lineage-sess-2", "lineage-sess-4"] {
        let row = find(&root, id).unwrap();
        let left = &row["children"][0];
        assert_eq!(left["style"]["axis"], "horizontal");
        assert_eq!(left["style"]["flex_grow"], 1);
        let title = left["children"].as_array().unwrap().last().unwrap();
        assert_eq!(title["truncate"], true);
        assert_eq!(row["children"][1]["style"]["axis"], "horizontal");
    }
    let controls = &find(&root, "lineage-sess-2").unwrap()["children"][1];
    assert_eq!(controls["children"][0]["mono"], true);
    assert!(find(controls, "cancel-running").is_some());
}

#[test]
fn page_has_one_local_back_control_without_drawer_constraints() {
    let host = host();
    host.seed_studio(json!({"drawer":"closed","selected_session_id":"sess-1"}));
    let root = page(&host, "compact");
    assert_eq!(root["style"]["compact_pane"]["placement"], "page");
    assert_eq!(root["style"]["key"], "workbench-frame");
    assert!(root["style"]["width"].is_null());
    let back = find(&root, "workbench-back").unwrap();
    assert_eq!(back["service"], "client.pane");
    assert_eq!(back["action_id"], "close");
    assert_eq!(back["payload"], json!({}));
    assert!(find(&root, "workbench-close").is_none());
    for width in ["wide", "unknown"] {
        assert!(find(&page(&host, width), "workbench-back").is_none());
    }
}

#[test]
fn page_actions_leave_desktop_focus_drawer_and_file_untouched() {
    for viewport in ["compact", "medium"] {
        let host = host();
        let desktop = json!({"drawer":"closed","focus":true,"selected_session_id":"sess-1",
            "selected_file":"desktop.md","active_view":"chat"});
        host.seed_studio(desktop.clone());
        let root = page(&host, viewport);
        assert_eq!(host.studio(), desktop);
        assert!(invoke(&host, &root, "workbench-refresh"));
        assert!(invoke(&host, &root, "changes-collapse-toggle"));
        assert!(invoke(&host, &root, "drawer-tab-files"));
        let files = page(&host, viewport);
        assert!(invoke(&host, &files, "file-src/main.rs"));
        assert!(page(&host, viewport).to_string().contains("File preview"));
        assert!(invoke(&host, &files, "drawer-tab-agents"));
        assert_eq!(
            find(&page(&host, viewport), "drawer-tab-agents").unwrap()["active"],
            true
        );
        let mut actual = host.studio();
        actual.as_object_mut().unwrap().remove("workbench_page");
        assert_eq!(actual, desktop);
        assert!(!render(&host).contains("workbench-frame"));
        host.seed_studio(json!({"selected_session_id":"sess-2"}));
        assert!(!invoke(&host, &files, "file-src/main.rs"));
        host.seed_studio(json!({"selected_session_id":"sess-1","active_view":"settings"}));
        assert!(!invoke(&host, &root, "drawer-tab-agents"));
    }
}

#[test]
fn page_preserves_extension_tabs_and_falls_back_when_unloaded() {
    let mut host = host();
    host.seed_studio(json!({"selected_session_id":"sess-1","drawer":"files"}));
    host.responses.insert(
        "service.ui.shell.list_extensions".into(),
        json!({
            "drawer_tabs":[{"id":"extra","icon":"box","label":"Extra","slot":"extra-pane"}]
        }),
    );
    host.responses.insert(
        "service.ui.shell.render_slot".into(),
        json!({
            "nodes":[{"type":"text","value":"Real extension content"}]
        }),
    );
    assert!(invoke(&host, &page(&host, "medium"), "drawer-tab-extra"));
    assert!(
        page(&host, "medium")
            .to_string()
            .contains("Real extension content")
    );
    let wide = page(&host, "wide");
    assert_eq!(find(&wide, "drawer-tab-files").unwrap()["active"], true);
    assert!(find(&wide, "workbench-close").is_some());
    assert!(find(&wide, "workbench-back").is_none());
    host.responses.clear();
    let fallback = page(&host, "medium");
    assert_eq!(
        find(&fallback, "drawer-tab-changes").unwrap()["active"],
        true
    );
}
