use super::{FakeHost, SERVICE, api, block_on, dispatch_state, plugin_entry};
use crate::manifest::{OFFICIAL_PUBLIC_KEY, OFFICIAL_REPO_ID, OFFICIAL_REPO_URL};
use crate::model::{RepoMeta, RepoPluginEntry, SignedRepoIndex};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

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
