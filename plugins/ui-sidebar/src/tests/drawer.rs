use super::*;
use crate::state::{self, StudioState};

fn viewport(host: &FakeHost, viewport: &str) -> Value {
    render_viewport(host, viewport, "desktop")
}

#[allow(clippy::unwrap_used)]
fn render_viewport(host: &FakeHost, viewport: &str, form_factor: &str) -> Value {
    let request = json!({"client_context":{"viewport":viewport, "form_factor":form_factor}});
    block_on(api::dispatch(host, SERVICE, "render_ui", request)).unwrap()["root"].take()
}

fn item<'a>(menu: &'a Value, action_id: &str) -> &'a Value {
    menu["items"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["action_id"] == action_id))
        .unwrap_or(&Value::Null)
}

#[test]
fn desktop_devices_opens_the_same_settings_tab_in_both_rails() {
    let host = FakeHost::default();
    for (size, id) in [("wide", "sidebar-profile-menu"), ("compact", "rail-more")] {
        let root = viewport(&host, size);
        let menu = find(&root, id).unwrap();
        let devices = menu["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == "nav-devices")
            .unwrap();
        assert_eq!(devices["label"], "Devices");
        assert_eq!(devices["service"], "service.ui.shell");
        assert_eq!(devices["action_id"], "set_view");
        assert_eq!(
            devices["payload"],
            json!({"view":"settings","tab":"devices"})
        );
    }
}

#[test]
fn drawer_ignores_but_preserves_collapsed_desktop_sidebar() {
    let host = FakeHost::default();
    host.seed_session("train", "Train timetable", None);
    let studio = StudioState {
        sidebar_open: false,
        selected_session_id: Some("train".into()),
        ..Default::default()
    };
    block_on(state::save(&host, &studio)).unwrap();
    for size in ["compact", "medium"] {
        let root = viewport(&host, size);
        assert_eq!(root["style"]["full_height"], true);
        assert!(root["style"]["width"].is_null());
        assert!(!root.to_string().contains("window_controls"));
        assert!(find(&root, "rail-toggle").is_none());
        assert!(find(&root, "thread-train").is_some());
    }
    assert_eq!(block_on(state::load(&host)).unwrap(), studio);
    for root in [
        viewport(&host, "wide"),
        viewport(&host, "unknown"),
        tree(&host),
    ] {
        assert_eq!(root["style"]["width"], 48);
        assert!(find(&root, "rail-toggle").is_some());
        assert!(find(&root, "thread-train").is_none());
    }
}

#[test]
fn drawer_exposes_worker_thread_actions_and_local_close() {
    let host = FakeHost::default();
    host.seed_session("train", "Train timetable", None);
    let studio = StudioState {
        selected_session_id: Some("train".into()),
        ..Default::default()
    };
    block_on(state::save(&host, &studio)).unwrap();
    let root = viewport(&host, "compact");
    let close = find(&root, "rail-close").unwrap();
    assert_eq!(close["service"], "client.pane");
    assert_eq!(close["action_id"], "close");
    assert_eq!(close["payload"], json!({}));
    let create = find(&root, "rail-new-thread").unwrap();
    assert_eq!(create["service"], SERVICE);
    assert_eq!(create["action_id"], "new_thread");
    let train = find(&root, "thread-train").unwrap();
    assert_eq!(train["type"], "clickable");
    assert_eq!(train["active"], true);
    assert_eq!(train["service"], "service.ui.shell");
    assert_eq!(train["plugin_id"], crate::manifest::ID);
    assert_eq!(train["action_id"], "select_session");
    assert_eq!(train["payload"], json!({"session_id":"train"}));
    assert!(train["children"].to_string().contains("Train timetable"));
}

#[test]
fn drawer_groups_quiet_threads_with_independent_action_menus() {
    let host = FakeHost::default();
    host.seed_session("a", "Pinned title", None);
    host.seed_session("b", "A long conversation\nwith a second line", None);
    host.running.lock().unwrap().insert("b".into());
    assert!(action(&host, "pin_thread", json!({"session_id":"a"})).ok);
    let root = viewport(&host, "compact");
    let rows = find(&root, "sidebar-threads").unwrap()["children"]
        .as_array()
        .unwrap();
    assert_eq!(rows[1]["children"][0]["value"], "Pinned");
    assert!(find(&rows[2], "thread-a").is_some());
    assert_eq!(rows[3]["children"][0]["value"], "Threads");
    let thread = find(&rows[4], "thread-b").unwrap();
    assert!(
        thread["children"]
            .to_string()
            .contains("A long conversation with a second line")
    );
    assert!(thread["children"].to_string().contains("spinner"));
    assert!(!thread["children"].to_string().contains("This machine"));
    assert!(find(thread, "thread-menu-b").is_none());
    verify_actions(&root);
}

fn verify_actions(root: &Value) {
    for (id, pin) in [("a", "unpin_thread"), ("b", "pin_thread")] {
        let menu = find(root, &format!("thread-menu-{id}")).unwrap_or(&Value::Null);
        assert_eq!(menu["icon"], "ellipsis");
        assert_eq!(menu["variant"], "icon");
        assert_eq!(menu["items"][0]["action_id"], pin);
        assert_eq!(menu["items"][1]["action_id"], "rename_thread");
        let copy = item(menu, "copy");
        assert_eq!(copy["service"], "client.clipboard");
        assert_eq!(copy["payload"], json!({"text":id}));
        assert!(copy["subtitle"].is_null());
        for action_id in [pin, "archive_session", "rename_thread"] {
            let control = item(menu, action_id);
            assert_eq!(control["service"], SERVICE);
            assert_eq!(control["payload"], json!({"session_id":id}));
        }
    }
}

#[test]
fn expanded_desktop_keeps_window_chrome_and_hover_actions() {
    let host = FakeHost::default();
    host.seed_session("a", "Old layout", None);
    let wide = viewport(&host, "wide");
    assert_eq!(wide, tree(&host));
    assert!(find(&wide, "thread-archive-a").is_some());
    assert!(find(&wide, "thread-menu-a").is_none());
    assert!(wide.to_string().contains("window_controls"));
}

#[test]
fn drawer_archive_keeps_undo_and_collapses_history() {
    let host = FakeHost::default();
    host.seed_session("a", "Garden plans", None);
    host.seed_session("b", "Timetable", None);
    let id = json!({"session_id":"a"});
    assert!(action(&host, "archive_session", id.clone()).ok);
    let root = viewport(&host, "medium");
    assert!(find(&root, "thread-a").is_none());
    assert!(find(&root, "sidebar-archived-toggle").is_some());
    assert!(find(&root, "undo-archive").is_some());
    assert!(!block_on(state::load_sidebar_ui(&host)).archived_open);
}

#[test]
fn drawer_filters_and_renames_archived_results_inline() {
    let host = FakeHost::default();
    host.seed_session("a", "Garden plans", None);
    host.seed_session("b", "Timetable", None);
    let id = json!({"session_id":"a"});
    assert!(action(&host, "archive_session", id.clone()).ok);
    let root = viewport(&host, "medium");
    let field = &root["children"][0]["children"][0];
    assert_eq!(field["style"]["change_action"], "set_search");
    assert_eq!(field["children"][0]["type"], "text_input");
    assert_eq!(field["children"][0]["submit_action"], "search_submit");
    assert!(action(&host, "set_search", json!({"value":"gArDen"})).ok);
    let root = viewport(&host, "medium");
    assert!(find(&root, "thread-b").is_none());
    assert!(find(&root, "thread-a").is_some());
    let menu = find(&root, "thread-menu-a").unwrap();
    assert_eq!(item(menu, "unarchive_session")["payload"], id);
    assert_eq!(item(menu, "delete_session")["payload"], id);
    assert!(
        action(
            &host,
            "rename_thread",
            item(menu, "rename_thread")["payload"].clone()
        )
        .ok
    );
    let dialog = viewport(&host, "medium");
    assert!(find(&dialog, "save-title").is_some());
    assert!(action(&host, "close_modal", Value::Null).ok);
    assert!(action(&host, "clear_search", Value::Null).ok);
    assert!(find(&viewport(&host, "medium"), "thread-a").is_none());
}

#[test]
fn drawer_search_submits_the_matching_workspace_and_keeps_wide_behavior() {
    let host = FakeHost::default();
    *host.projects.lock().unwrap() = serde_json::from_value(json!({
        "projects":[{"id":"demo","name":"Garden","root_path":"/garden"}]
    }))
    .unwrap();
    let query = json!({"text":"gard"});
    assert!(action(&host, "set_search", query.clone()).ok);
    let root = viewport(&host, "compact");
    let project = find(&root, "result-workspace-demo").unwrap();
    assert_eq!(project["action_id"], "new_thread");
    assert_eq!(project["payload"], json!({"project_id":"demo"}));
    assert!(action(&host, "search_submit", query.clone()).ok);
    assert!(host.projects.lock().unwrap().active_project_id.is_none());
    let submit = json!({
        "client_context":{"viewport":"compact"},
        "surface_id":"left-rail", "plugin_id":crate::manifest::ID, "service":SERVICE,
        "action_id":"search_submit", "payload":query
    });
    assert_eq!(
        block_on(api::dispatch(&host, SERVICE, "ui_action", submit)).unwrap()["ok"],
        true
    );
    assert_eq!(
        host.projects.lock().unwrap().active_project_id.as_deref(),
        Some("demo")
    );
    assert!(
        block_on(state::load(&host))
            .unwrap()
            .search_query
            .is_empty()
    );
}

#[test]
fn drawer_keeps_account_extensions_and_direct_settings_outside_scroll() {
    let host = FakeHost {
        updates: 2,
        ..Default::default()
    };
    host.shell_views
        .lock()
        .unwrap()
        .push(json!({"id":"extra","title":"Extra","icon":"box"}));
    *host.accounts.lock().unwrap() = Some(json!({"accounts":[{
        "id":"workspace", "plugin_id":"identity", "service":"account", "label":"Workspace",
        "status":"signed_in", "identity":"Pat", "icon":"user", "sign_out_action":"logout"
    }]}));
    let root = viewport(&host, "compact");
    let dock = root["children"].as_array().unwrap().last().unwrap();
    let settings = find(dock, "rail-settings").unwrap();
    assert_eq!(settings["service"], "service.ui.shell");
    assert_eq!(settings["action_id"], "set_view");
    assert_eq!(
        settings["payload"],
        json!({"view":"settings","tab":"__index"})
    );
    assert_eq!(settings["type"], "clickable");
    assert_drawer_profile(settings, "Workspace", "Connected", "success");
    assert!(!settings["children"].to_string().contains("Pat"));
    assert!(find(dock, "sidebar-profile-menu").is_none());
    let more = find(dock, "rail-more").unwrap();
    assert_eq!(
        item(more, "request_sign_out")["payload"]["action_id"],
        "logout"
    );
    let items = more["items"].as_array().unwrap();
    assert!(items.iter().any(|i| i["payload"]["tab"] == "workspaces"));
    assert!(
        items
            .iter()
            .any(|i| i["payload"]["view"] == "plugins" && i["badge"] == "2")
    );
    assert!(items.iter().any(|i| i["payload"]["view"] == "extra"));
}

#[test]
fn workspace_search_describes_portable_and_unavailable_projects() {
    let host = FakeHost::default();
    *host.projects.lock().unwrap() = serde_json::from_value(json!({
        "projects":[
            {"id":"repo","name":"Garden","root_path":"","remote_url":"ssh://host/org/demo.git"},
            {"id":"missing","name":"Garden tools","root_path":" "}
        ]
    }))
    .unwrap();
    assert!(action(&host, "set_search", json!({"text":"gard"})).ok);
    let root = viewport(&host, "compact");
    let repo = find(&root, "result-workspace-repo").unwrap();
    assert_eq!(repo["icon"], "git-branch");
    assert_eq!(repo["subtitle"], "host/org/demo · New thread");
    let missing = find(&root, "result-workspace-missing").unwrap();
    assert_eq!(missing["icon"], "globe");
    assert_eq!(
        missing["subtitle"],
        "Only available on another device · New thread"
    );
}

fn assert_drawer_profile(settings: &Value, title: &str, subtitle: &str, tone: &str) {
    let labels = &settings["children"][1]["children"];
    assert_eq!(labels[0]["value"], title);
    let status = &labels[1]["children"];
    assert_eq!(status[0]["type"], "status_dot");
    assert_eq!(status[0]["tone"], tone);
    assert_eq!(status[0]["size"], 5);
    assert_eq!(status[1]["value"], subtitle);
    let text_tone = match tone {
        "warning" | "danger" => tone,
        _ => "muted",
    };
    assert_eq!(status[1]["tone"], text_tone);
}

fn account_host(status: &str, identity: &str, detail: Option<&str>) -> FakeHost {
    FakeHost {
        accounts: Mutex::new(Some(json!({"accounts":[{
            "id":"workspace", "plugin_id":"identity", "service":"account", "label":"Workspace",
            "status":status, "identity":identity, "icon":"user", "detail":detail
        }]}))),
        ..Default::default()
    }
}

fn assert_profiles(host: &FakeHost, title: &str, subtitle: &str, tone: &str) {
    let wide = viewport(host, "wide");
    let menu = find(&wide, "sidebar-profile-menu").unwrap_or(&Value::Null);
    assert_eq!(menu["label"], title);
    assert_eq!(menu["subtitle"], subtitle);
    assert_eq!(menu["status_tone"], tone);
    for size in ["compact", "medium"] {
        let root = render_viewport(host, size, "mobile");
        assert_drawer_profile(
            find(&root, "rail-settings").unwrap_or(&Value::Null),
            title,
            subtitle,
            tone,
        );
    }
}

#[test]
fn signed_in_profiles_show_provider_instead_of_identity() {
    for identity in ["pat@example.test", "provider.example.test"] {
        let host = account_host("signed_in", identity, None);
        assert_profiles(&host, "Workspace", "Connected", "success");
    }
}

#[test]
fn collapsed_signed_in_profile_remains_avatar_only() {
    let host = account_host("signed_in", "pat@example.test", None);
    let studio = StudioState {
        sidebar_open: false,
        ..Default::default()
    };
    block_on(state::save(&host, &studio)).unwrap();
    let root = viewport(&host, "wide");
    let menu = find(&root, "sidebar-profile-menu").unwrap();
    assert_eq!(menu["label"], "");
    assert!(menu["subtitle"].is_null());
    assert_eq!(menu["status_tone"], "success");
}

#[test]
fn profiles_preserve_account_states_and_runtime_fallback() {
    for (status, detail, title, subtitle, tone) in [
        ("signing_in", None, "Workspace", "Signing in...", "warning"),
        ("error", None, "Workspace", "Account error", "danger"),
        ("error", Some("Expired"), "Workspace", "Expired", "danger"),
        (
            "signed_out",
            None,
            "Local Workspace",
            "Not signed in",
            "muted",
        ),
    ] {
        assert_profiles(&account_host(status, "Pat", detail), title, subtitle, tone);
    }
    assert_profiles(
        &FakeHost::default(),
        "Nacho Studio",
        "This machine",
        "success",
    );
}
