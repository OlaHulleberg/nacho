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
fn lineage_rows_describe_agents_on_hover() {
    let mut host = host();
    host.seed_studio(json!({"drawer":"changes","selected_session_id":"sess-1"}));
    let title = "Review the lineage sidebar hover card implementation";
    host.responses.insert(
        "service.orchestration.list_task_views".into(),
        json!({"tasks":[{
            "task_id":"live", "parent_session_id":"sess-1", "child_session_id":"sess-2",
            "title":title, "work_state":"working", "summary":"Partial", "started_at_ms":1,
            "provider_id":"harness", "model":"large", "reasoning_effort":"high",
            "role":"review", "isolation":"worktree", "runtime_id":"local",
            "worktree_branch":"task/live", "worktree_path":"/home/me/trees/live",
            "permission_mode":"auto_accept_edits",
            "task":format!("Check\n\n  this {}", "x".repeat(400))
        }, {
            "task_id":"old", "parent_session_id":"sess-1", "child_session_id":"sess-4",
            "title":"Old", "work_state":"failed", "started_at_ms":1, "finished_at_ms":4_320_001,
            "provider_id":"gone", "model":"raw-model", "summary":"Partial", "error":"Exit\n1"
        }]}),
    );
    host.responses.insert(
        "service.providers.get_state".into(),
        json!({"ready":true,"active_provider_id":"harness","active_model":"large","providers":[{
            "id":"harness","label":"Harness","protocol":"acp","default_base_url":"",
            "env_var":null,"models":["large"],"model_labels":{"large":"Large 2"},"key_source":"missing"
        }]}),
    );
    assert!(action(&host, "toggle_previous_agents", json!({})).ok);
    let root = page(&host, "wide");
    let card = |id| find(&root, id).unwrap()["style"]["hover_card"].clone();
    let live = card("lineage-sess-2");
    assert_eq!(live["title"], title);
    assert_eq!(live["status"], json!({"label":"Running","tone":"accent","started_at_ms":1}));
    let rows = |card: &Value| {
        let rows = card["rows"].as_array().cloned().unwrap_or_default();
        rows.iter()
            .map(|row| [&row["label"], &row["value"]].map(|v| v.as_str().unwrap().to_owned()))
            .collect::<Vec<_>>()
    };
    let expected = [
        ["Model", "Large 2 · Harness"],
        ["Reasoning", "high"],
        ["Role", "review"],
        ["Isolation", "worktree · local"],
        ["Branch", "task/live"],
        ["Worktree", "…/trees/live"],
        ["Permissions", "auto accept edits"],
    ];
    assert_eq!(rows(&live), expected);
    assert_eq!(live["sections"].as_array().unwrap().len(), 1);
    let task = live["sections"][0]["text"].as_str().unwrap();
    assert!(task.starts_with("Check this x") && task.ends_with('…'));
    assert_eq!(task.chars().count(), 280);
    assert_eq!(live["footer"], "live · sess-2");
    let old = card("lineage-sess-4");
    assert_eq!(old["status"], json!({"label":"Failed · 1h 12m","tone":"danger"}));
    assert_eq!(rows(&old), [["Model", "raw-model · gone"]]);
    assert_eq!(
        old["sections"],
        json!([{"label":"Error","text":"Exit 1","tone":"danger"}])
    );
}

#[test]
fn skewed_clocks_omit_durations() {
    let mut host = host();
    host.seed_studio(json!({"drawer":"changes","selected_session_id":"sess-1"}));
    host.responses.insert(
        "service.orchestration.list_task_views".into(),
        json!({"tasks":[
            {"task_id":"live", "parent_session_id":"sess-1", "child_session_id":"sess-2",
             "title":"Live", "work_state":"working", "started_at_ms":u64::MAX},
            {"task_id":"old", "parent_session_id":"sess-1", "child_session_id":"sess-4",
             "title":"Old", "work_state":"result_available", "started_at_ms":9, "finished_at_ms":1}
        ]}),
    );
    assert!(action(&host, "toggle_previous_agents", json!({})).ok);
    let root = page(&host, "wide");
    for (id, label) in [("lineage-sess-2", "Running"), ("lineage-sess-4", "Done")] {
        let row = find(&root, id).unwrap();
        assert_eq!(row["style"]["hover_card"]["status"]["label"], label);
        assert!(!row["children"][1].to_string().contains("\"mono\":true"));
    }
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

fn lineage_ids(entries: &[crate::lineage::LineageEntry]) -> Vec<&str> {
    entries.iter().map(|e| e.session.id.as_str()).collect()
}

#[test]
fn lineage_ignores_update_order_in_both_sections() {
    let host = host();
    host.seed_studio(json!({"selected_session_id":"root"}));
    assert!(action(&host, "toggle_previous_agents", json!({})).ok);
    let studio = block_on(state::load(&host)).unwrap();
    *host.remote_running.lock().unwrap() = vec!["z".into(), "b".into(), "a".into()];
    let active = ["z", "b", "a"].map(String::from).into();
    let mut sessions: Vec<nacho_contracts::session::SessionMeta> =
        [("z", 1), ("a", 2), ("b", 2), ("y", 1), ("d", 2), ("c", 2)]
            .into_iter()
            .map(|(id, created)| {
                serde_json::from_value(json!({
                    "id":id,"title":id,"parent_session_id":"root","created_at_ms":created
                }))
                .unwrap()
            })
            .collect();
    for _ in 0..2 {
        sessions.reverse();
        for (index, session) in sessions.iter_mut().enumerate() {
            session.updated_at_ms = 100 - index as u64;
        }
        let view = block_on(crate::lineage::load(
            &host,
            &studio,
            &sessions,
            &active,
            &[],
        ));
        assert_eq!(lineage_ids(&view.running), ["z", "a", "b"]);
        assert_eq!(lineage_ids(&view.previous), ["y", "c", "d"]);
    }
}

#[test]
fn previous_keeps_recent_six_and_earlier_selection_in_order() {
    let host = host();
    let sessions: Vec<_> = (1..=10)
        .rev()
        .map(|n| {
            serde_json::from_value(json!({
                "id":n.to_string(),"title":"Child","parent_session_id":"root","created_at_ms":n
            }))
            .unwrap()
        })
        .collect();
    assert!(action(&host, "toggle_previous_agents", json!({})).ok);
    for selected in ["root", "2"] {
        host.seed_studio(json!({"selected_session_id":selected}));
        let studio = block_on(state::load(&host)).unwrap();
        let view = block_on(crate::lineage::load(
            &host,
            &studio,
            &sessions,
            &Default::default(),
            &[],
        ));
        let expected = ["2", "5", "6", "7", "8", "9", "10"];
        assert_eq!(
            lineage_ids(&view.previous),
            &expected[usize::from(selected == "root")..]
        );
    }
}

#[test]
fn synthetic_agents_ignore_late_start_times() {
    let mut host = host();
    host.seed_studio(json!({"selected_session_id":"root"}));
    let studio = block_on(state::load(&host)).unwrap();
    for start in [None, Some(30)] {
        let tasks = [(2, "a", Some(20)), (1, "z", start)].map(|(seq, id, time)| {
            json!({
                "task_id":id,"parent_session_id":"root","child_session_id":id,"title":id,
                "work_state":"working","created_seq":seq,"started_at_ms":time
            })
        });
        host.responses.insert(
            "service.orchestration.list_task_views".into(),
            json!({"tasks":tasks}),
        );
        let view = block_on(crate::lineage::load(
            &host,
            &studio,
            &[],
            &Default::default(),
            &[],
        ));
        assert_eq!(lineage_ids(&view.running), ["z", "a"]);
    }
}

#[test]
fn fallback_panel_keeps_last_twelve_in_creation_order() {
    let host = host();
    host.seed_studio(json!({"drawer":"agents"}));
    let studio = block_on(state::load(&host)).unwrap();
    let tasks: Vec<_> = (1..=14)
        .map(|n| {
            json!({
                "task_id":n.to_string(),"parent_session_id":"root","child_session_id":n.to_string(),
                "title":"Child","work_state":"working","created_seq":n,"updated_seq":n,
                "role":"general","depth":1,"task":"Review"
            })
        })
        .collect();
    let view = block_on(crate::agents::load_from_batch(
        &host,
        &studio,
        None,
        Some(json!({"tasks":tasks})),
    ));
    let panel = serde_json::to_value(crate::agents::panel(&view, &studio)).unwrap();
    let ids: Vec<_> = panel
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["id"].as_str())
        .collect();
    assert_eq!(
        ids,
        (3..=14)
            .map(|n| format!("agent-task-{n}"))
            .collect::<Vec<_>>()
    );
}

#[test]
fn finished_task_does_not_show_running_when_child_session_idle() {
    let mut host = host();
    host.seed_studio(json!({"selected_session_id":"root"}));
    assert!(action(&host, "toggle_previous_agents", json!({})).ok);
    let studio = block_on(state::load(&host)).unwrap();
    host.responses.insert(
        "service.storage.kv_list".into(),
        json!({"entries":[{"key":"idle","value":{"running":true}}]}),
    );
    let sessions = [serde_json::from_value(
        json!({"id":"idle","title":"Idle","parent_session_id":"root","kind":"subagent"}),
    )
    .unwrap()];
    for work_state in ["working", "result_available"] {
        host.responses.insert("service.orchestration.list_task_views".into(),json!({"tasks":[{"task_id":"old","parent_session_id":"root","child_session_id":"idle","title":"Idle","work_state":work_state,"created_seq":1}]}));
        let view = block_on(crate::lineage::load(
            &host,
            &studio,
            &sessions,
            &["idle".into()].into(),
            &[],
        ));
        assert!(view.running.is_empty());
        assert_eq!(lineage_ids(&view.previous), ["idle"]);
    }
}
