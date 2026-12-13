use super::{FakeHost, SERVICE, api, block_on, dispatch_state, plugin_entry, sign_test_index};
use crate::api::updates::order_updates;
use crate::manifest::{ID, OFFICIAL_PUBLIC_KEY, OFFICIAL_REPO_ID, OFFICIAL_REPO_URL};
use crate::model::{CatalogPlugin, CatalogStatus, RepoMeta, RepoPluginEntry, SignedRepoIndex};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

pub(super) const ORIGIN: &str = "https://origin.test";
const OTHER: &str = "https://other.test";

pub(super) fn publish(host: &FakeHost, url: &str, seed: u8, entries: Vec<RepoPluginEntry>) {
    let (index, _) = sign_test_index([seed; 32], url, entries);
    host.set_http(&format!("{url}/index.json"), 200, index);
}

pub(super) fn install(host: &FakeHost, ids: &[&str]) {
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
    let state = dispatch_state(&host, "refresh_repos", Value::Null);
    assert_eq!(state.updates_available, 1);
    let state = dispatch_state(&host, "apply_updates", json!({"ids":["tool"]}));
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
fn batch_and_auto_updates_report_each_failure_and_leave_batch_untouched() {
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
    assert_eq!(state.updates_available, 3);
    assert_eq!(state.catalog[2].installed_version.as_deref(), Some("1.0.0"));
    let err = block_on(api::dispatch(
        &host,
        SERVICE,
        "apply_updates",
        json!({"ids":["broken","missing","working"]}),
    ))
    .unwrap_err();
    assert!(err.message.contains("broken"));
}

#[test]
fn live_plugins_without_an_origin_require_an_explicit_source_for_bulk_updates() {
    let host = FakeHost::default();
    let entry = plugin_entry("nacho.ui.sidebar", "9.0.0", "0.1.0", b"other");
    host.set_http(&entry.wasm_url, 200, STANDARD.encode(b"other"));
    publish(&host, OTHER, 2, vec![entry]);
    dispatch_state(&host, "add_repo", json!({"url": OTHER}));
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

fn seed_official_index(host: &FakeHost, plugins: Vec<RepoPluginEntry>) {
    let index = SignedRepoIndex {
        format_version: 1,
        repo: RepoMeta {
            name: "Nacho Official".to_owned(),
            owner: "Ola Hulleberg".to_owned(),
            description: "Official signed WASM plugin repository for Nacho.".to_owned(),
            url: OFFICIAL_REPO_URL.to_owned(),
            public_key: OFFICIAL_PUBLIC_KEY.to_owned(),
            auth: None,
        },
        generated_at: "1795970000".to_owned(),
        plugins,
        signature: "00".repeat(64),
    };
    host.store.lock().unwrap().insert(
        ("plugin_repos".to_owned(), format!("idx:{OFFICIAL_REPO_ID}")),
        serde_json::to_value(&index).unwrap(),
    );
}

fn catalog_item(id: &str, provides: &[&str], requires: &[&str]) -> CatalogPlugin {
    CatalogPlugin {
        id: id.to_owned(),
        name: id.to_owned(),
        version: "0.2.0".to_owned(),
        summary: String::new(),
        category: "ui".to_owned(),
        provides: provides.iter().map(|s| (*s).to_owned()).collect(),
        requires: requires.iter().map(|s| (*s).to_owned()).collect(),
        min_contracts_version: "0.1.0".to_owned(),
        wasm_url: String::new(),
        sha256: String::new(),
        size_bytes: 0,
        source_url: String::new(),
        repo_id: OFFICIAL_REPO_ID.to_owned(),
        repo_name: "Nacho Official".to_owned(),
        repo_owner: "Ola Hulleberg".to_owned(),
        installed_version: Some("0.1.0".to_owned()),
        status: CatalogStatus::UpdateAvailable,
        persisted_wasm: false,
        icon: None,
    }
}

#[test]
fn bundled_live_plugins_update_via_update_all_from_pinned_official_repo_in_dependency_order() {
    let host = FakeHost::default();
    host.set_kernel_status(json!({
        "contracts_version": "0.1.0",
        "plugins": [
            { "id": "nacho.alpha-consumer", "version": "0.1.0" },
            { "id": "nacho.zeta-provider", "version": "0.1.0" },
            { "id": ID, "version": "0.1.0" }
        ]
    }));
    let mut consumer = plugin_entry("nacho.alpha-consumer", "0.2.0", "0.1.0", b"wasm-consumer");
    consumer.requires = vec!["service.zeta".to_owned()];
    let mut provider = plugin_entry("nacho.zeta-provider", "0.2.0", "0.1.0", b"wasm-provider");
    provider.provides = vec!["service.zeta".to_owned()];
    let mut self_plugin = plugin_entry(ID, "0.2.0", "0.1.0", b"wasm-self");
    self_plugin.provides = vec!["service.plugin_repos".to_owned()];
    host.set_http(&consumer.wasm_url, 200, STANDARD.encode(b"wasm-consumer"));
    host.set_http(&provider.wasm_url, 200, STANDARD.encode(b"wasm-provider"));
    host.set_http(&self_plugin.wasm_url, 200, STANDARD.encode(b"wasm-self"));
    seed_official_index(&host, vec![consumer, self_plugin, provider]);

    let state = dispatch_state(&host, "update_all", Value::Null);
    assert_eq!(state.updates_available, 0);
    assert_eq!(
        *host.loaded.lock().unwrap(),
        vec![
            STANDARD.encode(b"wasm-provider"),
            STANDARD.encode(b"wasm-consumer"),
            STANDARD.encode(b"wasm-self"),
        ]
    );
    let installed_key = ("plugin_repos".to_owned(), "installed".to_owned());
    let installed = host.store.lock().unwrap()[&installed_key].clone();
    assert_eq!(installed[ID]["version"], "0.2.0");
    assert_eq!(
        installed["nacho.zeta-provider"]["repo_id"],
        OFFICIAL_REPO_ID
    );
    assert_eq!(
        installed["nacho.alpha-consumer"]["repo_id"],
        OFFICIAL_REPO_ID
    );
}

#[test]
fn official_repo_with_mismatched_key_is_rejected_for_unpinned_bulk_updates() {
    let host = FakeHost::default();
    let _ = dispatch_state(&host, "get_state", Value::Null);
    let sources_key = ("plugin_repos".to_owned(), "sources".to_owned());
    host.store.lock().unwrap().get_mut(&sources_key).unwrap()[0]["public_key"] =
        json!("ff".repeat(32));
    let entry = plugin_entry("nacho.ui.sidebar", "0.2.0", "0.1.0", b"tampered-official");
    host.set_http(&entry.wasm_url, 200, STANDARD.encode(b"tampered-official"));
    seed_official_index(&host, vec![entry]);

    let err = block_on(api::dispatch(&host, SERVICE, "update_all", Value::Null)).unwrap_err();
    assert!(
        err.message
            .contains("nacho.ui.sidebar has no recorded origin")
    );
    assert!(host.loaded.lock().unwrap().is_empty());
}

#[test]
fn order_updates_sorts_topologically_breaks_cycles_and_places_plugin_repos_last() {
    let items = vec![
        catalog_item(ID, &["service.plugin_repos"], &[]),
        catalog_item("plugin.consumer", &["service.c"], &["service.provider"]),
        catalog_item("plugin.provider", &["service.provider"], &[]),
        catalog_item("plugin.cycle-b", &["service.cb"], &["service.ca"]),
        catalog_item("plugin.cycle-a", &["service.ca"], &["service.cb"]),
        catalog_item("plugin.after-self", &[], &["service.plugin_repos"]),
    ];
    let ids: Vec<String> = order_updates(items).into_iter().map(|i| i.id).collect();
    assert_eq!(
        ids,
        vec![
            "plugin.after-self",
            "plugin.provider",
            "plugin.consumer",
            "plugin.cycle-a",
            "plugin.cycle-b",
            ID,
        ]
    );
}

#[test]
fn update_all_emits_updating_plugins_upfront_then_shrinks_one_by_one() {
    let host = FakeHost::default();
    install(&host, &["alpha", "beta", "gamma"]);
    let plugins: Vec<_> = ["alpha", "beta", "gamma"]
        .map(|id| {
            let entry = plugin_entry(id, "2.0.0", "0.1.0", b"v2");
            host.set_http(&entry.wasm_url, 200, STANDARD.encode(b"v2"));
            entry
        })
        .into();
    publish(&host, ORIGIN, 1, plugins);
    dispatch_state(&host, "refresh_repos", Value::Null);
    host.emitted_updating.lock().unwrap().clear();

    let state = dispatch_state(&host, "update_all", Value::Null);
    assert!(state.updating_plugins.is_empty());
    assert_eq!(state.updates_available, 0);
    assert_eq!(
        *host.emitted_updating.lock().unwrap(),
        vec![
            vec!["alpha".to_owned(), "beta".to_owned(), "gamma".to_owned()],
            vec!["beta".to_owned(), "gamma".to_owned()],
            vec!["gamma".to_owned()],
            Vec::<String>::new(),
        ]
    );
}

#[test]
fn update_all_clears_updating_plugins_even_when_updates_fail() {
    let host = FakeHost::default();
    install(&host, &["broken", "good"]);
    let plugins: Vec<_> = ["broken", "good"]
        .map(|id| plugin_entry(id, "2.0.0", "0.1.0", b"good"))
        .into();
    host.set_http(&plugins[0].wasm_url, 200, STANDARD.encode(b"bad"));
    host.set_http(&plugins[1].wasm_url, 200, STANDARD.encode(b"good"));
    publish(&host, ORIGIN, 1, plugins);
    dispatch_state(&host, "refresh_repos", Value::Null);
    host.emitted_updating.lock().unwrap().clear();

    let err = block_on(api::dispatch(&host, SERVICE, "update_all", Value::Null)).unwrap_err();
    assert_eq!(err.code, "update_failed");
    let state = dispatch_state(&host, "get_state", Value::Null);
    assert!(state.updating_plugins.is_empty());
    assert_eq!(
        *host.emitted_updating.lock().unwrap(),
        vec![
            vec!["broken".to_owned(), "good".to_owned()],
            vec!["good".to_owned()],
            Vec::<String>::new(),
        ]
    );
}

const PROVIDER: &str = "service.update_provider.first";

pub(super) fn managed(
    host: &FakeHost,
    service: &str,
    method: &str,
    _input: Value,
) -> Result<Value, crate::host::HostError> {
    host.managed_calls
        .lock()
        .unwrap()
        .push(format!("{service} {method}"));
    Ok(Value::Null)
}

#[test]
fn sync_never_installs_and_manual_updates_work_without_coordinator() {
    let host = FakeHost::default();
    install(&host, &["tool", "held"]);
    host.set_kernel_status(json!({"active_services":[PROVIDER]}));
    host.store.lock().unwrap().insert(
        ("plugin_repos".into(), "settings".into()),
        json!({"auto_update":true}),
    );
    let entries = ["tool", "held"].map(|id| {
        let entry = plugin_entry(id, "2.0.0", "0.1.0", b"next");
        host.set_http(&entry.wasm_url, 200, STANDARD.encode(b"next"));
        entry
    });
    publish(&host, ORIGIN, 1, entries.into());
    let result = dispatch_state(&host, "refresh_repos", Value::Null);
    assert_eq!(result.updates_available, 2);
    *host.busy.lock().unwrap() = true;
    let batch = json!({"ids":["tool"]});
    let deferred = dispatch_state(&host, "apply_updates", batch.clone());
    assert!(deferred.deferred && deferred.updated.is_empty());
    assert_eq!(deferred.updates_available, 2);
    *host.busy.lock().unwrap() = false;
    let updated = dispatch_state(&host, "apply_updates", batch);
    assert_eq!(updated.updates_available, 1);
    assert_eq!(updated.updated["tool"], "2.0.0");
    *host.busy.lock().unwrap() = true;
    let result = dispatch_state(
        &host,
        "update_plugin",
        json!({"plugin_id":"held","skip_reconcile":true}),
    );
    assert_eq!(result.updates_available, 0);
    assert!(host.managed_calls.lock().unwrap().is_empty());
    assert!(
        host.store
            .lock()
            .unwrap()
            .keys()
            .all(|(_, k)| !matches!(k.as_str(), "updating_plugins" | "syncing" | "update_notice"))
    );
}

#[test]
fn update_all_dispatch_reports_reconciliation_and_skip_reconcile_suppresses_it() {
    let host = FakeHost::default();
    install(&host, &["tool"]);
    let entry = plugin_entry("tool", "2.0.0", "0.1.0", b"next");
    host.set_http(&entry.wasm_url, 200, STANDARD.encode(b"next"));
    publish(&host, ORIGIN, 1, vec![entry]);
    dispatch_state(&host, "refresh_repos", Value::Null);
    let result = dispatch_state(&host, "update_all", Value::Null);
    assert_eq!(result.update_summary.as_deref(), Some("reconciled"));
    assert_eq!(host.managed_calls.lock().unwrap().len(), 1);
}
