use nacho_contracts::acp_remote::{
    AcpCheckVersionsReq, AcpHarnessUpdateSpec, AcpUpdatePhase, RegisterAcpHarnessReq,
};
use nacho_contracts::services;
use serde_json::json;

use super::{
    FakeHost, api, block_on, encode, set_json_resp, setup_configured_host, updatable_harness,
};
use crate::updates;

fn minimum_host() -> FakeHost {
    let host = setup_configured_host();
    let mut harness = updatable_harness("demo-cli", "Demo CLI");
    harness.update.as_mut().unwrap().min_major_version = Some(2);
    block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "register_harness",
        encode(&RegisterAcpHarnessReq { harness }).unwrap(),
    ))
    .unwrap();
    set_json_resp(
        &host.versions_response,
        json!({"versions":[{"harness_id":"demo-cli","installed":true,"version":"1.4.2"}]})
            .to_string(),
    );
    host
}

#[test]
fn absent_minimum_round_trips_without_changing_legacy_profiles() {
    let spec: AcpHarnessUpdateSpec = serde_json::from_value(json!({})).unwrap();
    assert_eq!(spec.min_major_version, None);
    assert_eq!(serde_json::to_value(spec).unwrap(), json!({}));
}

#[test]
fn versions_forward_the_minimum_and_require_an_update_without_a_newer_release() {
    let host = minimum_host();
    let req = AcpCheckVersionsReq {
        force: true,
        ..Default::default()
    };
    for response in [
        json!({}),
        json!({"version":"1.0.0"}),
        json!({"version":"unmatched"}),
    ] {
        set_json_resp(&host.upstream_response, response.to_string());
        let statuses = block_on(updates::check_versions(&host, &req)).unwrap();
        assert_eq!(statuses[0].installed_version.as_deref(), Some("1.4.2"));
        assert!(statuses[0].update_available);
    }
    let requests = host.http_requests.lock().unwrap();
    let body = requests
        .iter()
        .find(|(url, _)| url.ends_with("/v1/versions/check"))
        .unwrap();
    assert_eq!(
        body.1.as_ref().unwrap()["harnesses"][0]["update"]["min_major_version"],
        2
    );
}

#[test]
fn manual_update_cannot_skip_or_report_success_below_minimum() {
    let host = minimum_host();
    set_json_resp(
        &host.upstream_response,
        json!({"version":"1.0.0"}).to_string(),
    );
    set_json_resp(
        &host.update_response,
        json!({"harness_id":"demo-cli","installed":true,"installed_version":"1.4.2"}).to_string(),
    );
    let status = block_on(updates::update_harness_rpc(&host, "demo-cli")).unwrap();
    assert_eq!(status.phase, AcpUpdatePhase::Unchanged);
    assert!(status.update_available);
    assert_eq!(host.update_calls.lock().unwrap().len(), 1);
    *host.update_response.lock().unwrap() = None;
    let status = block_on(updates::update_harness_rpc(&host, "demo-cli")).unwrap();
    assert_eq!(status.phase, AcpUpdatePhase::Succeeded);
    assert!(!status.update_available);
}

#[test]
fn cached_legacy_version_is_flagged_even_when_both_probes_fail() {
    let host = minimum_host();
    let mut cached =
        super::sample_version_status("demo-cli", "1.4.2", "1.4.2", AcpUpdatePhase::Idle);
    cached.update_available = false;
    let statuses = std::collections::BTreeMap::from([("http:demo-cli", cached)]);
    block_on(crate::store::put(
        &host,
        crate::manifest::NAMESPACE,
        "version_statuses",
        &statuses,
    ))
    .unwrap();
    for slot in [&host.upstream_response, &host.versions_response] {
        *slot.lock().unwrap() = Some(super::HttpResponse {
            status: 503,
            headers: Default::default(),
            body: String::new(),
        });
    }
    let statuses = block_on(updates::check_versions(
        &host,
        &AcpCheckVersionsReq::default(),
    ))
    .unwrap();
    assert!(statuses[0].update_available);
    assert!(statuses[0].latest_version.is_none());
}
