use super::*;

use nacho_contracts::acp_remote::{
    AcpHarnessAuthReq, AcpHarnessVersionStatus, AcpProxyInstalledVersion,
    AcpProxyVersionsCheckRes, AcpUpdatePhase,
};
use serde_json::{Value, json};

use crate::manifest::{NAMESPACE, UPDATE_SERVICE};
use crate::updates;

fn seed_statuses(host: &FakeHost, entries: &[(&str, AcpHarnessVersionStatus)]) {
    let map: BTreeMap<String, AcpHarnessVersionStatus> = entries
        .iter()
        .map(|(key, status)| ((*key).to_owned(), status.clone()))
        .collect();
    block_on(crate::store::put(host, NAMESPACE, "version_statuses", &map)).unwrap();
}

fn version_statuses(host: &FakeHost, host_id: &str) -> Vec<AcpHarnessVersionStatus> {
    block_on(updates::load_version_statuses(host, host_id))
}

fn managed_apply(host: &FakeHost, id: &str, background: bool) -> Value {
    block_on(api::dispatch(
        host,
        UPDATE_SERVICE,
        "apply",
        json!({"id": id, "background": background}),
    ))
    .unwrap()
}

#[test]
fn updating_status_rejects_overlap_without_clobbering_it() {
    let host = setup_updatable_host();
    let mut updating =
        sample_version_status("demo-cli", "1.0.0", "2.0.0", AcpUpdatePhase::Updating);
    updating.updated_at_ms = Some(updates::now_epoch_ms());
    seed_statuses(&host, &[("http:demo-cli", updating.clone())]);

    let req = encode(&AcpHarnessAuthReq {
        harness_id: "demo-cli".to_owned(),
    })
    .unwrap();
    let err = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "update_harness",
        req,
    ))
    .unwrap_err();
    assert_eq!(err.code, "acp_update_busy");
    assert!(host.update_calls.lock().unwrap().is_empty());
    let after = version_statuses(&host, "http");
    assert_eq!(after[0].phase, AcpUpdatePhase::Updating);
    assert_eq!(after[0].updated_at_ms, updating.updated_at_ms);

    let result = managed_apply(&host, "demo-cli", false);
    assert_eq!(result["outcome"], "deferred_busy");
    assert_eq!(result["ok"], true);
    assert!(host.update_calls.lock().unwrap().is_empty());
    assert_eq!(version_statuses(&host, "http")[0].phase, AcpUpdatePhase::Updating);
}

#[test]
fn busy_conflict_never_overwrites_a_newer_succeeded_status() {
    let host = setup_updatable_host();
    let previous = sample_version_status("demo-cli", "1.0.0", "2.0.0", AcpUpdatePhase::Idle);
    seed_statuses(&host, &[("http:demo-cli", previous)]);
    let mut succeeded =
        sample_version_status("demo-cli", "2.0.0", "2.0.0", AcpUpdatePhase::Succeeded);
    succeeded.installed_version = Some("2.0.0".to_owned());
    succeeded.update_available = false;
    succeeded.updated_at_ms = Some(updates::now_epoch_ms());
    *host.update_side_effect.lock().unwrap() = Some(succeeded.clone());
    *host.update_response.lock().unwrap() = Some(HttpResponse {
        status: 409,
        headers: BTreeMap::new(),
        body: String::new(),
    });

    let result = managed_apply(&host, "demo-cli", false);
    assert_eq!(result["outcome"], "deferred_busy");
    let after = version_statuses(&host, "http");
    assert_eq!(after[0].phase, AcpUpdatePhase::Succeeded);
    assert_eq!(after[0].installed_version.as_deref(), Some("2.0.0"));
    assert!(!after[0].update_available);
}

#[test]
fn update_all_skips_failure_finalization_on_busy_conflict() {
    let host = setup_updatable_host();
    let previous = sample_version_status("demo-cli", "1.0.0", "2.0.0", AcpUpdatePhase::Idle);
    seed_statuses(&host, &[("http:demo-cli", previous)]);
    let mut succeeded =
        sample_version_status("demo-cli", "2.0.0", "2.0.0", AcpUpdatePhase::Succeeded);
    succeeded.update_available = false;
    succeeded.updated_at_ms = Some(updates::now_epoch_ms());
    *host.update_side_effect.lock().unwrap() = Some(succeeded);
    *host.update_response.lock().unwrap() = Some(HttpResponse {
        status: 409,
        headers: BTreeMap::new(),
        body: String::new(),
    });

    let results = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "update_all_harnesses",
        Value::Null,
    ))
    .unwrap();
    assert!(results.as_array().unwrap().is_empty());
    let after = version_statuses(&host, "http");
    assert_eq!(after[0].phase, AcpUpdatePhase::Succeeded);
}

#[test]
fn background_apply_skips_cold_host_without_waking_it() {
    let host = setup_ephemeral_host();
    block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "register_harness",
        encode(&RegisterAcpHarnessReq {
            harness: updatable_harness("demo-cli", "Demo CLI"),
        })
        .unwrap(),
    ))
    .unwrap();
    let mut available =
        sample_version_status("demo-cli", "1.0.0", "2.0.0", AcpUpdatePhase::Idle);
    available.host_id = "custom".to_owned();
    seed_statuses(&host, &[("custom:demo-cli", available)]);
    host.ensure_refresh_flags.lock().unwrap().clear();
    host.update_calls.lock().unwrap().clear();

    let result = managed_apply(&host, "demo-cli", true);
    assert_eq!(result["outcome"], "skipped");
    assert_eq!(result["ok"], true);
    assert!(host.ensure_refresh_flags.lock().unwrap().is_empty());
    assert!(host.update_calls.lock().unwrap().is_empty());
}

#[test]
fn background_check_respects_cached_latest_version_ttl() {
    let host = setup_updatable_host();
    set_json_resp(
        &host.versions_response,
        serde_json::to_string(&AcpProxyVersionsCheckRes {
            versions: vec![AcpProxyInstalledVersion {
                harness_id: "demo-cli".to_owned(),
                installed: true,
                version: Some("1.0.0".to_owned()),
                detail: None,
            }],
        })
        .unwrap(),
    );
    let cache = json!({
        "demo-cli": {
            "version": "2.0.0",
            "fetched_at_ms": updates::now_epoch_ms(),
            "last_known": "2.0.0",
            "source_url": "https://upstream.example.com/latest"
        }
    });
    block_on(crate::store::put(
        &host,
        NAMESPACE,
        "latest_versions",
        &cache,
    ))
    .unwrap();
    set_json_resp(&host.upstream_response, r#"{"version":"2.0.0"}"#.to_owned());
    host.http_requests.lock().unwrap().clear();

    let result = block_on(api::dispatch(
        &host,
        UPDATE_SERVICE,
        "check",
        json!({"id": "demo-cli", "background": true}),
    ))
    .unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["outcome"], "applied");
    let requests = host.http_requests.lock().unwrap();
    assert!(
        !requests
            .iter()
            .any(|(url, _)| url.contains("upstream.example.com"))
    );
    assert!(requests.iter().any(|(url, _)| url.ends_with("/v1/versions/check")));
}

#[test]
fn host_reset_event_clears_host_version_statuses_and_dismissals() {
    let host = FakeHost::default();
    let first = sample_version_status("demo-cli", "1.0.0", "2.0.0", AcpUpdatePhase::Idle);
    let mut other =
        sample_version_status("other-cli", "1.0.0", "2.0.0", AcpUpdatePhase::Idle);
    other.host_id = "other".to_owned();
    seed_statuses(
        &host,
        &[("http:demo-cli", first), ("other:other-cli", other)],
    );
    let dismissed = BTreeMap::from([
        ("http:demo-cli".to_owned(), "2.0.0".to_owned()),
        ("other:other-cli".to_owned(), "2.0.0".to_owned()),
    ]);
    block_on(crate::store::put(
        &host,
        NAMESPACE,
        "dismissed_updates",
        &dismissed,
    ))
    .unwrap();
    host.emitted.lock().unwrap().clear();

    block_on(api::handle_event(
        &host,
        topics::UI_UPDATED,
        json!({"kind": "acp_remote", "host_id": "http", "host_reset": true}),
    ))
    .unwrap();
    assert!(version_statuses(&host, "http").is_empty());
    assert_eq!(version_statuses(&host, "other").len(), 1);
    assert!(
        block_on(updates::load_dismissed_for_host(&host, "http")).is_empty()
    );
    assert_eq!(
        block_on(updates::load_dismissed_for_host(&host, "other")).len(),
        1
    );
    assert!(host.emitted.lock().unwrap().iter().any(|t| t == topics::UI_UPDATED));
}

#[test]
fn stale_updating_status_auto_expires_after_five_minutes() {
    let host = FakeHost::default();
    let now = updates::now_epoch_ms();
    let mut stale =
        sample_version_status("stale-cli", "1.0.0", "2.0.0", AcpUpdatePhase::Updating);
    stale.updated_at_ms = Some(now.saturating_sub(301_000));
    let mut fresh =
        sample_version_status("fresh-cli", "1.0.0", "2.0.0", AcpUpdatePhase::Updating);
    fresh.updated_at_ms = Some(now);
    seed_statuses(
        &host,
        &[("http:stale-cli", stale), ("http:fresh-cli", fresh)],
    );

    let statuses = version_statuses(&host, "http");
    let stale_after = statuses
        .iter()
        .find(|status| status.harness_id == "stale-cli")
        .unwrap();
    assert_eq!(stale_after.phase, AcpUpdatePhase::Idle);
    assert_eq!(stale_after.message, None);
    let fresh_after = statuses
        .iter()
        .find(|status| status.harness_id == "fresh-cli")
        .unwrap();
    assert_eq!(fresh_after.phase, AcpUpdatePhase::Updating);
}
