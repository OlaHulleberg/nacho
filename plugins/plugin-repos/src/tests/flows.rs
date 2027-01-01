use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

use super::mock_host::MockHost;
use super::{signed_index, unsigned_index};

const RAW_BASE: &str = "https://raw.githubusercontent.com/a/one/main";
const RAW_INDEX: &str = "https://raw.githubusercontent.com/a/one/main/index.json";
const OFFICIAL_INDEX: &str = "https://repo.nachoapp.dev/index.json";
const WASM_URL: &str = "https://example.com/nacho_plugin_demo.wasm";

fn serve_index(host: &MockHost, url: &str, index: &crate::model::SignedRepoIndex) {
    let body = serde_json::to_string(index).unwrap();
    host.serve(url, 200, json!({ "etag": "v1" }), &body);
}

fn source<'a>(state: &'a Value, url: &str) -> &'a Value {
    let sources = state["sources"].as_array().unwrap();
    sources.iter().find(|item| item["url"] == url).unwrap()
}

#[test]
fn unsigned_github_repository_is_added_and_revalidated() {
    let host = MockHost::default();
    serve_index(&host, RAW_INDEX, &unsigned_index());
    let state = host.run("add_repo", json!({ "url": "a/one" })).unwrap();
    let added = source(&state, RAW_BASE);
    assert_eq!(added["public_key"], "");
    assert_eq!(added["fingerprint"], "");
    assert_eq!(added["plugin_count"], 1);
    host.serve(RAW_INDEX, 304, json!({}), "");
    let refreshed = host
        .run("refresh_repos", json!({ "repo_id": added["id"] }))
        .unwrap();
    assert_eq!(source(&refreshed, RAW_BASE)["last_error"], Value::Null);
}

#[test]
fn signed_repository_cannot_become_unsigned() {
    let host = MockHost::default();
    serve_index(&host, RAW_INDEX, &signed_index());
    let state = host.run("add_repo", json!({ "url": "a/one" })).unwrap();
    let added = source(&state, RAW_BASE).clone();
    assert_ne!(added["public_key"], "");
    serve_index(&host, RAW_INDEX, &unsigned_index());
    let refreshed = host
        .run("refresh_repos", json!({ "repo_id": added["id"] }))
        .unwrap();
    let current = source(&refreshed, RAW_BASE);
    assert_eq!(current["public_key"], added["public_key"]);
    assert_ne!(current["last_error"], Value::Null);
}

#[test]
fn unsigned_repository_is_rejected_when_a_fingerprint_is_given() {
    let host = MockHost::default();
    serve_index(&host, RAW_INDEX, &unsigned_index());
    let request = json!({ "url": "a/one", "fingerprint": "ABCD" });
    let error = host.run("add_repo", request).unwrap_err();
    assert_eq!(error.code, "unsigned_index");
}

#[test]
fn official_host_rejects_unsigned_index_when_added_again() {
    let host = MockHost::default();
    serve_index(&host, OFFICIAL_INDEX, &unsigned_index());
    host.run("remove_repo", json!({ "repo_id": "nacho-official" }))
        .unwrap();
    let request = json!({ "url": "https://repo.nachoapp.dev" });
    let error = host.run("add_repo", request).unwrap_err();
    assert_eq!(error.code, "unsigned_index");
}

#[test]
fn listed_plugin_without_a_checksum_is_not_installed() {
    let host = MockHost::default();
    serve_index(&host, RAW_INDEX, &unsigned_index());
    host.run("add_repo", json!({ "url": "a/one" })).unwrap();
    let body = STANDARD.encode(b"\0asm");
    host.serve("https://example.com/demo.wasm", 200, json!({}), &body);
    let error = host
        .run("install_plugin", json!({ "plugin_id": "extras.demo" }))
        .unwrap_err();
    assert_eq!(error.code, "missing_checksum");
}

fn add_direct(host: &MockHost) -> Value {
    let state = host.run("add_repo", json!({ "url": WASM_URL })).unwrap();
    assert!(host.requested().is_empty());
    source(&state, WASM_URL).clone()
}

#[test]
fn direct_wasm_url_installs_with_its_real_manifest() {
    for method in ["install_plugin", "install_plugins"] {
        let host = MockHost::default();
        let added = add_direct(&host);
        host.serve(WASM_URL, 200, json!({}), &STANDARD.encode(b"\0asm"));
        let item = json!({ "plugin_id": "nacho_plugin_demo", "repo_id": added["id"] });
        let request = if method == "install_plugins" {
            json!({ "plugins": [item] })
        } else {
            item
        };
        host.run(method, request).unwrap();
        let state = host
            .run("refresh_repos", json!({ "repo_id": added["id"] }))
            .unwrap();
        let entry = &state["catalog"][0];
        assert_eq!(entry["id"], "nacho.demo");
        assert_eq!(entry["version"], "4.5.6");
        assert_eq!(entry["status"], "installed");
        assert_eq!(host.requested(), [WASM_URL]);
    }
}

#[test]
fn direct_url_that_is_not_wasm_is_rejected() {
    let host = MockHost::default();
    add_direct(&host);
    host.serve(WASM_URL, 200, json!({}), &STANDARD.encode("<html>"));
    let request = json!({ "plugin_id": "nacho_plugin_demo" });
    let error = host.run("install_plugin", request).unwrap_err();
    assert_eq!(error.code, "invalid_wasm_body");
}
