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
