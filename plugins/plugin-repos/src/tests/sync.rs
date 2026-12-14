use super::updates::{ORIGIN, install, publish};
use super::{FakeHost, SERVICE, api, block_on, dispatch_state};
use crate::manifest::ID;
use serde_json::{Value, json};

#[test]
fn rejected_index_retains_last_verified_catalog_and_reports_failure() {
    let host = FakeHost::default();
    install(&host, &["tool"]);
    let before = dispatch_state(&host, "get_state", Value::Null);
    let source = before
        .sources
        .iter()
        .find(|s| s.id == "origin-test")
        .unwrap();
    assert!(source.verified_at_secs.is_some());
    publish(&host, ORIGIN, 2, vec![]);
    let req = json!({"surface_id":"plugins","plugin_id":ID,"service":SERVICE,
        "action_id":"refresh_repos","payload":{"repo_id":"origin-test"}});
    let outcome = block_on(api::dispatch(&host, SERVICE, "ui_action", req.clone())).unwrap();
    assert_eq!(outcome["ok"], false);
    let after = dispatch_state(&host, "get_state", Value::Null);
    assert_eq!(before.catalog, after.catalog);
    assert!(after.syncing.is_empty());
    let failed = after
        .sources
        .iter()
        .find(|s| s.id == "origin-test")
        .unwrap();
    assert_eq!(failed.verified_at_secs, source.verified_at_secs);
    assert!(failed.last_error.as_ref().unwrap().contains("signing key"));
    publish(&host, ORIGIN, 1, vec![]);
    let outcome = block_on(api::dispatch(&host, SERVICE, "ui_action", req)).unwrap();
    assert_eq!(outcome["ok"], true);
    let empty = dispatch_state(&host, "get_state", Value::Null);
    assert!(empty.catalog.is_empty());
    assert!(
        empty
            .sources
            .iter()
            .find(|s| s.id == "origin-test")
            .unwrap()
            .last_error
            .is_none()
    );
}

#[test]
fn form_validation_stays_in_repository_state_and_clears_after_retry() {
    let host = FakeHost::default();
    let mut req = json!({"surface_id":"plugins","plugin_id":ID,"service":SERVICE,
        "action_id":"submit_repository","payload":{"fields":{"repo_add_url":"invalid"}}});
    let outcome = block_on(api::dispatch(&host, SERVICE, "ui_action", req.clone())).unwrap();
    assert_eq!(outcome["ok"], false);
    assert!(outcome["message"].is_null());
    assert!(
        dispatch_state(&host, "get_state", Value::Null)
            .add_error
            .is_some()
    );
    publish(&host, ORIGIN, 1, vec![]);
    req["payload"]["fields"]["repo_add_url"] = json!(ORIGIN);
    let retry = block_on(api::dispatch(&host, SERVICE, "ui_action", req)).unwrap();
    assert_eq!(retry["ok"], true);
    assert!(
        dispatch_state(&host, "get_state", Value::Null)
            .add_error
            .is_none()
    );
}

#[test]
fn conditional_304_reuses_verified_index_and_200_still_enforces_ed25519() {
    use super::{http_resp, plugin_entry, sign_test_index};
    use std::sync::{Arc, Mutex};

    let host = FakeHost::default();
    let wasm = b"\0asm\x01\0\0\0etag-plugin";
    let entry = plugin_entry("etag.tool", "1.0.0", "0.1.0", wasm);
    let (valid_json, _) = sign_test_index([21u8; 32], "https://etag.example.test", vec![entry]);
    let tampered_json = valid_json.replace("Community Repo", "Tampered Repo");
    let mode = Arc::new(Mutex::new("ok"));
    let seen_inm = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let (mode_ref, inm_ref) = (mode.clone(), seen_inm.clone());
    host.set_http_handler(move |req| {
        if req.url != "https://etag.example.test/index.json" {
            return None;
        }
        let inm = req.headers.get("if-none-match").cloned();
        inm_ref.lock().unwrap().push(inm.clone());
        match *mode_ref.lock().unwrap() {
            "ok" if inm.as_deref() == Some("\"sha-v1\"") => {
                Some(http_resp(304, &[("etag", "\"sha-v1\"")], String::new()))
            }
            "ok" => Some(http_resp(200, &[("etag", "\"sha-v1\"")], valid_json.clone())),
            _ => Some(http_resp(
                200,
                &[("etag", "\"sha-bad\"")],
                tampered_json.clone(),
            )),
        }
    });

    let added = dispatch_state(&host, "add_repo", json!({ "url": "https://etag.example.test" }));
    let repo_id = added
        .sources
        .iter()
        .find(|s| s.url == "https://etag.example.test")
        .unwrap()
        .id
        .clone();
    assert_eq!(added.catalog.len(), 1);

    let refreshed = dispatch_state(&host, "refresh_repos", json!({ "repo_id": repo_id }));
    assert_eq!(refreshed.catalog.len(), 1);
    assert!(refreshed.sources.iter().find(|s| s.id == repo_id).unwrap().last_error.is_none());
    assert_eq!(
        *seen_inm.lock().unwrap(),
        vec![None, Some("\"sha-v1\"".to_owned())]
    );

    *mode.lock().unwrap() = "tampered";
    let rejected = dispatch_state(&host, "refresh_repos", json!({ "repo_id": repo_id }));
    let src = rejected.sources.iter().find(|s| s.id == repo_id).unwrap();
    assert!(src.last_error.as_deref().unwrap().contains("signature"));
    assert_eq!(rejected.catalog.len(), 1);
}

#[test]
fn multi_repo_refresh_uses_call_parallel_with_sequential_fallback() {
    use super::{http_resp, plugin_entry, sign_test_index};

    let host = FakeHost::default();
    let wasm = b"\0asm\x01\0\0\0multi";
    let (json_a, _) = sign_test_index(
        [23u8; 32],
        "https://repo-a.example.test",
        vec![plugin_entry("multi.a", "1.0.0", "0.1.0", wasm)],
    );
    let (json_b, _) = sign_test_index(
        [25u8; 32],
        "https://repo-b.example.test",
        vec![plugin_entry("multi.b", "1.0.0", "0.1.0", wasm)],
    );
    host.set_http_handler(move |req| match req.url.as_str() {
        "https://repo-a.example.test/index.json" => {
            Some(http_resp(200, &[("etag", "\"ea\"")], json_a.clone()))
        }
        "https://repo-b.example.test/index.json" => {
            Some(http_resp(200, &[("etag", "\"eb\"")], json_b.clone()))
        }
        _ => None,
    });
    let _ = dispatch_state(&host, "remove_repo", json!({ "repo_id": "nacho-official" }));
    let _ = dispatch_state(&host, "add_repo", json!({ "url": "https://repo-a.example.test" }));
    let _ = dispatch_state(&host, "add_repo", json!({ "url": "https://repo-b.example.test" }));

    *host.enable_call_parallel.lock().unwrap() = true;
    let par = dispatch_state(&host, "refresh_repos", Value::Null);
    assert_eq!(par.catalog.len(), 2);
    assert_eq!(*host.parallel_batches.lock().unwrap(), vec![2]);

    *host.enable_call_parallel.lock().unwrap() = false;
    let seq = dispatch_state(&host, "refresh_repos", Value::Null);
    assert_eq!(seq.catalog.len(), 2);
    assert_eq!(*host.parallel_batches.lock().unwrap(), vec![2]);
}
