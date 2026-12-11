use super::{FakeHost, SERVICE, api, block_on, dispatch_state, plugin_entry, sign_test_index};
use crate::model::{CatalogStatus, RepoPluginEntry};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

const ORIGIN: &str = "https://origin.test";
const OTHER: &str = "https://other.test";

fn publish(host: &FakeHost, url: &str, seed: u8, entries: Vec<RepoPluginEntry>) {
    let (index, _) = sign_test_index([seed; 32], url, entries);
    host.set_http(&format!("{url}/index.json"), 200, index);
}

fn install(host: &FakeHost, ids: &[&str]) {
    let plugins = ids
        .iter()
        .map(|id| {
            let entry = plugin_entry(id, "1.0.0", "0.1.0", b"first");
            host.set_http(&entry.wasm_url, 200, STANDARD.encode(b"first"));
            entry
        })
        .collect();
    publish(host, ORIGIN, 1, plugins);
    dispatch_state(host, "add_repo", json!({"url": ORIGIN}));
    for id in ids {
        dispatch_state(
            host,
            "install_plugin",
            json!({"plugin_id": id, "repo_id": "origin-test"}),
        );
    }
}

#[test]
fn origin_wins_over_higher_versions_and_changed_binaries_from_other_sources() {
    let host = FakeHost::default();
    let other = plugin_entry("tool", "9.0.0", "0.1.0", b"other");
    host.set_http(&other.wasm_url, 200, STANDARD.encode(b"other"));
    publish(&host, OTHER, 2, vec![other]);
    dispatch_state(&host, "add_repo", json!({"url": OTHER}));
    install(&host, &["tool"]);
    let state = dispatch_state(&host, "update_all", Value::Null);
    assert_eq!(state.catalog[0].repo_id, "origin-test");
    assert_eq!(state.catalog[0].status, CatalogStatus::Installed);
    let bad_req = json!({"plugin_id": "tool", "repo_id": "other-test"});
    let err = block_on(api::dispatch(&host, SERVICE, "update_plugin", bad_req)).unwrap_err();
    assert_eq!(err.code, "origin_mismatch");
    let patch = plugin_entry("tool", "1.0.0", "0.1.0", b"patch");
    host.set_http(&patch.wasm_url, 200, STANDARD.encode(b"patch"));
    publish(&host, ORIGIN, 1, vec![patch]);
    dispatch_state(&host, "set_auto_update", json!({"enabled": true}));
    let state = dispatch_state(&host, "refresh_repos", Value::Null);
    assert_eq!(state.updates_available, 0);
    assert_eq!(
        *host.loaded.lock().unwrap(),
        [STANDARD.encode(b"first"), STANDARD.encode(b"patch")]
    );
}

#[test]
fn disabled_removed_and_reused_sources_do_not_redirect_updates() {
    let host = FakeHost::default();
    install(&host, &["tool"]);
    let other = plugin_entry("tool", "2.0.0", "0.1.0", b"other");
    publish(&host, OTHER, 2, vec![other.clone()]);
    dispatch_state(&host, "add_repo", json!({"url": OTHER}));
    let disabled = json!({"repo_id": "origin-test", "enabled": false});
    let state = dispatch_state(&host, "toggle_repo", disabled.clone());
    assert!(state.catalog.is_empty());
    dispatch_state(&host, "remove_repo", disabled);
    publish(&host, ORIGIN, 3, vec![other]);
    let state = dispatch_state(&host, "add_repo", json!({"url": ORIGIN}));
    assert_eq!(state.updates_available, 0);
    dispatch_state(&host, "update_all", Value::Null);
    assert_eq!(host.loaded.lock().unwrap().len(), 1);
}

#[test]
fn batch_and_auto_updates_report_each_failure_and_continue() {
    let host = FakeHost::default();
    install(&host, &["broken", "missing", "working"]);
    let plugins: Vec<_> = ["broken", "missing", "working"]
        .map(|id| plugin_entry(id, "2.0.0", "0.1.0", b"second"))
        .into();
    host.set_http(&plugins[0].wasm_url, 200, STANDARD.encode(b"invalid"));
    host.set_http(&plugins[2].wasm_url, 200, STANDARD.encode(b"second"));
    publish(&host, ORIGIN, 1, plugins);
    dispatch_state(&host, "refresh_repos", Value::Null);
    let err = block_on(api::dispatch(&host, SERVICE, "update_all", Value::Null)).unwrap_err();
    assert_eq!(err.code, "update_failed");
    assert!(
        err.message
            .contains("broken (origin-test): wasm sha256 mismatch")
    );
    assert!(err.message.contains("missing (origin-test): HTTP 404"));
    let state = dispatch_state(&host, "get_state", Value::Null);
    assert_eq!(state.updates_available, 2);
    assert_eq!(state.catalog[2].installed_version.as_deref(), Some("2.0.0"));
    dispatch_state(&host, "set_auto_update", json!({"enabled": true}));
    let req = json!({
        "surface_id": "plugins", "plugin_id": "nacho.plugin-repos",
        "service": SERVICE, "action_id": "refresh_repos"
    });
    let response = block_on(api::dispatch(&host, SERVICE, "ui_action", req)).unwrap();
    assert_eq!(response["ok"], false);
    assert!(response["message"].as_str().unwrap().contains("broken"));
}

#[test]
fn live_plugins_without_an_origin_require_an_explicit_source_for_bulk_updates() {
    let host = FakeHost::default();
    let entry = plugin_entry("nacho.ui.sidebar", "9.0.0", "0.1.0", b"other");
    host.set_http(&entry.wasm_url, 200, STANDARD.encode(b"other"));
    publish(&host, OTHER, 2, vec![entry]);
    dispatch_state(&host, "add_repo", json!({"url": OTHER}));
    dispatch_state(&host, "set_auto_update", json!({"enabled": true}));
    dispatch_state(&host, "refresh_repos", Value::Null);
    let err = block_on(api::dispatch(&host, SERVICE, "update_all", Value::Null)).unwrap_err();
    assert!(
        err.message
            .contains("nacho.ui.sidebar has no recorded origin")
    );
    assert!(host.loaded.lock().unwrap().is_empty());
}

#[test]
fn legacy_install_records_stay_pinned_and_older_binaries_are_not_updates() {
    let host = FakeHost::default();
    install(&host, &["tool"]);
    let key = ("plugin_repos".to_owned(), "installed".to_owned());
    host.store.lock().unwrap().get_mut(&key).unwrap()["tool"]
        .as_object_mut()
        .unwrap()
        .remove("repo_public_key");
    let earlier = plugin_entry("tool", "0.9.0", "0.1.0", b"earlier");
    publish(&host, ORIGIN, 1, vec![earlier]);
    let other = plugin_entry("tool", "2.0.0", "0.1.0", b"other");
    publish(&host, OTHER, 2, vec![other]);
    dispatch_state(&host, "add_repo", json!({"url": OTHER}));
    let state = dispatch_state(&host, "refresh_repos", Value::Null);
    assert_eq!(state.updates_available, 0);
    assert_eq!(state.catalog[0].repo_id, "origin-test");
}
