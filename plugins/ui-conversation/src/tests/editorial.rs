use super::*;

fn catalog_host() -> FakeHost {
    let items = json!([
        {"id":"nacho.runtime.registry","name":"Registry","version":"2.0","installed_version":"1.0",
            "status":"update_available","repo_id":"r","summary":"Operate a workspace","category":"data",
            "provides":["service.format.a"], "requires":["service.formats", "service.http"],
            "size_bytes":4096,"sha256":"c0ffee","source_url":"source-path","wasm_url":"binary-path"},
        {"id":"nacho.ui.registry","name":"Registry","version":"1.0","installed_version":"1.0",
            "status":"update_available","repo_id":"r","category":"data","provides":["service.format.b"],"requires":["service.formats"]},
        {"id":"rare","name":"Rare","version":"1.1","repo_id":"r","category":"unusual","provides":["service.lone.a"]},
    ]);
    let host = FakeHost {
        plugin_repos: Mutex::new(json!({"catalog":items, "updates_available":2,
            "sources":[{"id":"r","name":"Signed","url":"source","fingerprint":"test-key","enabled":true}]})),
        ..Default::default()
    };
    host.seed_studio(json!({"active_view":"plugins","theme_mode":"light"}));
    host
}

#[test]
fn catalog_uses_contract_families_and_keeps_categories_during_search() {
    let host = catalog_host();
    let page = render(&host);
    for value in [
        "Customize",
        "plugins-tab-discover",
        "plugins-tab-collections",
        "plugins-tab-all",
        "plugins-tab-installed",
        "plugins-tab-updates",
        "plugins-tab-repos",
        "plugins-tab-local",
        "Discover",
        "Collections",
        "All plugins",
        "Installed",
        "Updates",
        "Repositories",
        "Load local WASM",
        "FEATURED COLLECTION",
        "Editor’s picks",
        "plugins-category-all",
        "plugins-category-formats",
        "plugins-category-other",
        "Runtime Registry",
        "UI Registry",
        "feature-false",
    ] {
        assert!(page.contains(value), "missing {value}");
    }
    assert!(!page.contains("plugin-sections"));
    assert!(!page.contains("plugins-category-lone"));
    assert!(
        action(
            &host,
            "set_plugin_search",
            json!({"fields":{"plugins_search":"Rare"}})
        )
        .ok
    );
    let results = render(&host);
    assert!(results.contains("plugins-category-formats"));
    assert!(!results.contains("Runtime Registry"));
    assert!(!results.contains("Editor’s picks"));
    assert!(results.contains("catalog-rare"));
}

#[test]
fn customize_horizontal_tabs_switch_across_all_sections() {
    let host = catalog_host();
    for (tab, expected) in [
        ("discover", "FEATURED COLLECTION"),
        ("collections", "guide-0"),
        ("all", "plugins-category-formats"),
        ("installed", "plugins-filter-all"),
        ("updates", "Update all"),
        ("repos", "Repositories"),
        ("local", "plugin_wasm_path"),
    ] {
        assert!(action(&host, "set_plugin_tab", json!({ "tab": tab })).ok);
        let rendered = render(&host);
        assert!(
            rendered.contains(expected),
            "tab {tab} missing {expected}"
        );
        assert!(!rendered.contains("plugin-sections"));
    }
    assert!(
        action(
            &host,
            "set_plugin_category",
            json!({ "category": "formats" })
        )
        .ok
    );
    let filtered = render(&host);
    assert!(filtered.contains("Runtime Registry"));
    assert!(!filtered.contains("catalog-rare"));
}

#[test]
fn details_expose_review_data_and_updates_distinguish_rebuilds() {
    let host = catalog_host();
    assert!(
        action(
            &host,
            "browse_plugins",
            json!({"detail":"nacho.runtime.registry"})
        )
        .ok
    );
    let detail = render(&host);
    for value in [
        "Access",
        "Make network requests",
        "Dependencies",
        "Security",
        "Ed25519",
        "SHA-256",
        "c0ffee",
        "test-key",
        "source-path",
        "binary-path",
        "4096 bytes",
        "1.0",
        "install_repo_plugin",
    ] {
        assert!(detail.contains(value), "missing {value}");
    }
    assert!(action(&host, "set_plugin_tab", json!({"tab":"updates"})).ok);
    host.settings_sections.lock().unwrap().push(json!({"id":"updates"}));
    let updates = render(&host);
    for value in [
        "v1.0 → v2.0",
        "Rebuilt package",
        "Update all",
        "repos-update-settings",
    ] {
        assert!(updates.contains(value), "missing {value}");
    }
}

#[test]
fn welcome_art_is_optional_and_active_history_starts_with_the_prompt() {
    let host = FakeHost::default();
    let new = render(&host);
    assert!(new.contains("What should we") && new.contains("build?"));
    assert!(new.contains("welcome-true") && !new.contains("starter-git"));
    assert!(action(&host, "set_artwork", json!({"checked":false})).ok);
    assert!(!render(&host).contains("welcome-true"));
    host.seed_studio(json!({"selected_session_id":"s","focus":true,"artwork":true}));
    host.events.lock().unwrap().insert(
        "s".into(),
        vec![
            tool_event(1, "user_message", json!({"content":"Inspect changes"})),
            tool_event(
                2,
                "tool_call",
                json!({"call_id":"x","name":"edit_file",
            "arguments":{"path":"file.rs","old_text":"a","new_text":"b"}}),
            ),
            tool_event(
                3,
                "tool_result",
                json!({"call_id":"x","result":{"ok":true,"additions":1,"deletions":1}}),
            ),
            tool_event(4, "assistant_message", json!({"content":"Done."})),
        ],
    );
    let active = render(&host);
    assert!(active.contains("diff_view") && active.contains("Exit focus"));
    assert!(!active.contains("mock-right-drawer"));
    assert!(!active.contains("data_base64"));
    assert!(!active.contains("\"Assistant\""));
    let root: Value = serde_json::from_str(&active).unwrap();
    let stream = find_scroll(&root["root"]).unwrap();
    assert_eq!(
        stream["children"][0]["children"][0]["style"]["hover_group"],
        "msg-1"
    );
}

fn find_scroll(node: &Value) -> Option<&Value> {
    if node["id"] == "chat-scroll" {
        return Some(node);
    }
    node["children"].as_array()?.iter().find_map(find_scroll)
}

fn find_by_id<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
    if node["id"] == id {
        return Some(node);
    }
    node["children"]
        .as_array()?
        .iter()
        .find_map(|child| find_by_id(child, id))
}

#[test]
fn updates_page_marks_updating_rows_and_update_all_button_as_loading() {
    let host = catalog_host();
    host.plugin_repos.lock().unwrap()["updating_plugins"] =
        json!(["nacho.runtime.registry", "nacho.ui.registry"]);
    assert!(action(&host, "set_plugin_tab", json!({"tab":"updates"})).ok);
    host.plugin_repos.lock().unwrap()["update_progress"] = json!("Checking runtime…");
    let tree: Value = serde_json::from_str(&render(&host)).unwrap();
    let root = &tree["root"];
    assert!(
        root["children"]
            .as_array()
            .unwrap()
            .iter()
            .all(|child| child["type"] != "spinner")
    );
    assert_eq!(
        find_by_id(root, "repos-update-all").unwrap()["loading"],
        true
    );
    assert_eq!(
        find_by_id(root, "repo-update-nacho.runtime.registry").unwrap()["loading"],
        true
    );
    assert_eq!(
        find_by_id(root, "repo-update-nacho.ui.registry").unwrap()["loading"],
        true
    );
}

#[test]
fn plugin_update_banner_keeps_partial_success_details() {
    let host = catalog_host();
    let message = "Updated 1 plugin · Failed: runtime busy. Retry in Settings → Updates.";
    host.plugin_repos.lock().unwrap()["update_summary"] = json!(message);
    let result = action(&host, "update_all_plugins", Value::Null);
    assert!(result.ok);
    assert_eq!(result.message.as_deref(), Some(message));
    assert!(render(&host).contains(message));
}

#[test]
fn preview_pending_and_recorded_messages_share_geometry_and_identity() {
    let host = FakeHost::default();
    let hero: Value = serde_json::from_str(&render(&host)).unwrap();
    let main = &hero["root"]["children"][1]["children"][0]["children"][0];
    let preview = &main["children"][0]["style"]["submit_preview"];
    assert_eq!(preview["field_id"], "prompt");
    assert_eq!(preview["action_id"], "send_prompt");
    assert_eq!(preview["replacement"]["style"]["animation"]["kind"], "fade_in");
    let first = &preview["replacement"]["children"][0]["children"][0];
    assert_eq!(first["style"]["animation"]["kind"], "slide_up");
    assert_eq!(first["children"][1]["style"]["height"], 22);
    let dock = &main["children"][1]["style"];
    assert_eq!(dock["layout_transition"]["on_action"], preview["action_id"]);
    block_on(crate::pending::save(&host, "", "repeat", &[], &[])).unwrap();
    let pending: Value = serde_json::from_str(&render(&host)).unwrap();
    let draft = &find_scroll(&pending["root"]).unwrap()["children"][0]["children"][0];
    assert_eq!(first["style"], draft["style"]);
    assert_eq!(first["children"][1], draft["children"][1]);
    host.seed_studio(json!({"selected_session_id":"sess-tools"}));
    host.events.lock().unwrap().insert(
        "sess-tools".into(),
        vec![tool_event(8, "user_message", json!({"content":"repeat"}))],
    );
    let saved: Value = serde_json::from_str(&render(&host)).unwrap();
    let list = find_scroll(&saved["root"]).unwrap();
    assert_eq!(list["style"]["key"], "sess-tools");
    let row = &list["children"][0]["children"][0];
    assert_eq!(row["style"]["key"], draft["style"]["key"]);
    assert_eq!(row["style"]["gap"], draft["style"]["gap"]);
    assert_eq!(row["children"][1]["style"]["height"], 22);
    assert!(find_by_id(row, "msg-link-8").is_some());
    let body = &saved["root"]["children"][1]["children"][0]["children"][0];
    assert_eq!(body["children"][1]["style"], *dock);
}
