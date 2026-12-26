use super::*;
use crate::sidebar_ui::WorkerUpdatePhase;
use base64::{Engine, engine::general_purpose::STANDARD};

pub(super) fn release(sequence: u64) -> crate::release::Release {
    crate::release::Release {
        worker_api: 6,
        min_api: 6,
        max_api: 6,
        do_schema: 1,
        tag: crate::release::default_channel(),
        sequence,
        git_sha: format!("{sequence:040x}"),
        build_id: format!("build-{sequence}"),
    }
}

fn set_config(host: &FakeHost, cfg: CloudflareConfig) {
    host.store.lock().unwrap_or_else(|e| e.into_inner()).insert(
        ("runtime_cf".to_owned(), "config".to_owned()),
        serde_json::to_value(cfg).expect("config"),
    );
}

pub(super) fn assert_worker_status(host: &FakeHost, status: &str, tone: &str) {
    let worker = host
        .last_registered()
        .target
        .inventory
        .expect("inventory")
        .resources
        .into_iter()
        .find(|row| row.kind == "Worker")
        .expect("worker row");
    assert_eq!(worker.status, status);
    assert_eq!(worker.tone, tone);
}

fn assert_stayed_ready(host: &FakeHost) {
    let registrations = host.registered();
    assert!(registrations.len() >= 2);
    for input in registrations {
        let registration: RegisterRuntimeReq = decode(input).unwrap();
        assert_eq!(registration.target.readiness, RuntimeReadiness::Ready);
    }
}

#[test]
fn automatic_update_failure_keeps_worker_ready_but_initial_setup_reports_progress() {
    let host = with_shell(vec![identity_response()]);
    set_config(&host, config());
    block_on(api::mount(&host)).unwrap();
    *host.http.lock().unwrap() = Some(json!({"status":200,"body":r#"{"ok":true,"worker_api":6}"#}));
    assert!(
        !block_on(crate::update::run_update_worker(&host, false))
            .unwrap()
            .ok
    );
    let state = block_on(crate::update::load_update_state(&host));
    assert_eq!(state.phase, WorkerUpdatePhase::Failed);
    assert_worker_status(&host, "update failed", "danger");
    assert_stayed_ready(&host);

    let initial = with_shell(vec![identity_response()]);
    assert!(block_on(provision::deploy_new(&initial, config())).is_err());
    assert_eq!(
        initial.last_registered().target.readiness,
        RuntimeReadiness::SettingUp
    );
}

#[path = "tests_busy.rs"]
pub(super) mod busy;

fn signed_bundle(seq: u64) -> (String, String) {
    use sha2::{Digest, Sha256};

    let index = json!({
        "worker_api": 6, "release": release(seq), "root": ".cloudflare/output/v1",
        "tools": {"cf": "1.3.0"}, "variants": {}
    })
    .to_string();
    let sums = format!(
        "{}  cf-build-output.json",
        hex_lower(Sha256::digest(&index))
    );
    (sums, index)
}

#[test]
fn verified_release_cache_re_verifies_on_digest_url_or_policy_change_and_rejects_env_mismatch() {
    let host = with_shell(vec![shell_ok(""), shell_ok(""), shell_ok("")]);
    set_config(&host, config());
    let (sums2, idx2) = signed_bundle(2);
    let (sums3, idx3) = signed_bundle(3);
    let health = json!({"ok": true, "worker_api": 6, "release": release(1)}).to_string();
    *host.http_responses.lock().unwrap() = [
        json!({"status": 200, "body": health, "headers": {}}),
        json!({"status": 200, "body": sums2, "headers": {"etag": "\"v2\""}}),
        json!({"status": 200, "body": "{}", "headers": {}}),
        json!({"status": 200, "body": idx2, "headers": {}}),
        json!({"status": 200, "body": health, "headers": {}}),
        json!({"status": 200, "body": sums3, "headers": {"etag": "\"v3\""}}),
        json!({"status": 200, "body": "{}", "headers": {}}),
        json!({"status": 200, "body": idx3, "headers": {}}),
    ]
    .into();
    let res2 = block_on(crate::update::check_worker(&host)).unwrap();
    assert_eq!(res2.data["available"]["sequence"], 2);
    let res3 = block_on(crate::update::check_worker(&host)).unwrap();
    assert_eq!(res3.data["available"]["sequence"], 3);
    assert_eq!(host.shell_requests().len(), 2);

    host.set_env("NACHO_CF_WORKER_BUNDLE_URL", "https://mirror.example/rel");
    *host.http_responses.lock().unwrap() = [
        json!({"status": 200, "body": health, "headers": {}}),
        json!({"status": 200, "body": sums3, "headers": {}}),
        json!({"status": 200, "body": "{}", "headers": {}}),
        json!({"status": 200, "body": idx3, "headers": {}}),
    ]
    .into();
    assert!(block_on(crate::update::check_worker(&host)).unwrap().ok);
    assert_eq!(host.shell_requests().len(), 3);
    assert!(
        host.http_requests()[9]["headers"]
            .get("if-none-match")
            .is_none()
    );

    host.set_env("CLOUDFLARE_ACCOUNT_ID", &"c".repeat(32));
    let mismatch = block_on(crate::update::check_worker(&host)).unwrap();
    assert!(!mismatch.ok);
    assert!(mismatch.message.unwrap().contains("mismatch"));
}

fn cloud_config() -> CloudflareConfig {
    let mut cfg = config();
    cfg.observe(crate::release::Observation {
        capabilities: vec!["cloud_updates_v1".into()],
        worker_api: 6,
        release: Some(release(1)),
        observed_at_ms: crate::release::now_ms(),
        highest_sequence: 1,
        manifest_digest: None,
    });
    cfg.available = Some(release(2));
    cfg
}

fn health_body(seq: u64) -> String {
    json!({
        "ok": true,
        "worker_api": 6,
        "release": release(seq),
        "capabilities": ["cloud_updates_v1"]
    })
    .to_string()
}

fn digest(data: impl AsRef<[u8]>) -> String {
    use sha2::{Digest, Sha256};
    hex_lower(Sha256::digest(data))
}

fn lease_bundle() -> (String, String, Vec<u8>) {
    let (archive, files) = busy::archive();
    let asset = "cf-build-output-isolate.tar.gz";
    let index = json!({
        "worker_api": 6,
        "release": release(2),
        "root": ".cloudflare/output/v1",
        "tools": {"cf": "1.2.0"},
        "variants": {"isolate": {"asset": asset, "files": files}}
    })
    .to_string();
    let sums = format!(
        "{}  cf-build-output.json\n{}  {asset}",
        digest(&index),
        digest(&archive)
    );
    (sums, index, archive)
}

fn http_ok(body: impl Into<Value>) -> Value {
    let value = body.into();
    let text = if let Some(text) = value.as_str() {
        text.to_owned()
    } else {
        value.to_string()
    };
    json!({"status": 200, "headers": {}, "body": text})
}

fn lease_state(device_name: &str, expires_at_ms: i64) -> Value {
    let now = crate::release::now_ms();
    json!({
        "active": {
            "lease_id": 3,
            "device_id": "dev-abc",
            "device_name": device_name,
            "target_build_id": "build-2",
            "target_sequence": 2,
            "acquired_at_ms": now,
            "expires_at_ms": expires_at_ms
        },
        "last_rollout": null,
        "highest_sequence": 1
    })
}

fn lease_acquire_response() -> Value {
    let now = crate::release::now_ms();
    let state = lease_state("Workstation", now + 60_000);
    let mut body = json!({
        "status": "acquired",
        "lease_id": 7,
        "expires_at_ms": now + 60_000
    });
    body["state"] = state;
    http_ok(body)
}

fn lease_finish_response(outcome: &str) -> Value {
    let now = crate::release::now_ms();
    let state = json!({
        "active": null,
        "last_rollout": {
            "target_build_id": "build-2",
            "target_sequence": 2,
            "outcome": outcome,
            "device_id": "dev_test",
            "device_name": "Workstation",
            "updated_at_ms": now,
            "message": null
        },
        "highest_sequence": 2
    });
    http_ok(json!({"status": "finished", "state": state}))
}

fn update_prefix(sums: &str, index: &str, archive: &[u8]) -> Vec<Value> {
    vec![
        json!({"status": 200, "headers": {"etag": "\"v2\""}, "body": sums}),
        http_ok(json!({})),
        http_ok(index),
        http_ok(health_body(1)),
        http_ok(STANDARD.encode(archive)),
    ]
}

fn finish_requests(host: &FakeHost) -> Vec<Value> {
    host.http_requests()
        .into_iter()
        .filter(|request| {
            request["url"]
                .as_str()
                .is_some_and(|url| url.ends_with("/pool/deploy-lease"))
                && request["method"] == "POST"
        })
        .filter_map(|request| serde_json::from_str::<Value>(request["body"].as_str()?).ok())
        .collect()
}

#[test]
fn cloud_updates_acquires_lease_deploys_and_finishes_verified() {
    let (sums, index, archive) = lease_bundle();
    let host = FakeHost::default();
    set_config(&host, cloud_config());
    let mut responses = update_prefix(&sums, &index, &archive);
    responses.push(lease_acquire_response());
    responses.push(http_ok(health_body(2)));
    responses.push(lease_finish_response("verified"));
    *host.http_responses.lock().unwrap() = responses.into();
    *host.shell_responses.lock().unwrap() = [
        identity_response(),
        shell_ok(""),
        shell_ok("1.3.0\n"),
        shell_ok(""),
    ]
    .into();
    let result = block_on(crate::managed::dispatch(
        &host,
        "apply",
        json!({"id": "worker", "background": true}),
    ))
    .unwrap();
    assert_eq!(result["outcome"], "applied", "{result}");
    assert_eq!(result["data"]["changed"], true);
    let requests = finish_requests(&host);
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_eq!(requests[0]["action"], "acquire");
    assert_eq!(requests[0]["target_build_id"], "build-2");
    assert_eq!(requests[0]["target_sequence"], 2);
    assert_eq!(requests[0]["interactive"], false);
    assert_eq!(requests[0]["wait_ms"], 0);
    assert!(
        requests[0]["device_name"]
            .as_str()
            .is_some_and(|name| !name.is_empty())
    );
    assert_eq!(requests[1]["action"], "finish");
    assert_eq!(requests[1]["lease_id"], 7);
    assert_eq!(requests[1]["outcome"], "verified");
    assert!(host.http_requests().iter().all(|request| {
        !request["url"]
            .as_str()
            .unwrap_or_default()
            .ends_with("/pool/busy")
    }));
}

fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

#[path = "tests_update_recovery.rs"]
mod recovery;

#[test]
fn host_without_shell_keeps_ready_worker_and_defers_local_checks() {
    let host = FakeHost {
        shell_absent: true,
        ..Default::default()
    };
    set_config(&host, config());
    block_on(api::mount(&host)).unwrap();
    for response in [
        block_on(crate::update::check_worker(&host)).unwrap(),
        block_on(crate::update::run_update_worker(&host, false)).unwrap(),
    ] {
        assert!(response.ok);
        assert_eq!(response.data["deferred_cli"], true);
    }
    assert!(host.shell_requests().is_empty());
    assert_eq!(
        host.last_registered().target.readiness,
        RuntimeReadiness::Ready
    );
}

#[test]
fn interactive_busy_worker_uses_pause_lease_when_advertised() {
    let (sums, index, archive) = lease_bundle();
    let host = with_shell(vec![
        identity_response(),
        shell_ok(""),
        shell_ok("1.2.0"),
        shell_ok(""),
    ]);
    let mut cfg = cloud_config();
    let capability = "pause_resume_updates_v1";
    cfg.observed
        .as_mut()
        .unwrap()
        .capabilities
        .push(capability.into());
    set_config(&host, cfg);
    *host.active_work.lock().unwrap() = 1;
    let mut responses = update_prefix(&sums, &index, &archive);
    let mut health: Value = serde_json::from_str(&health_body(1)).unwrap();
    health["capabilities"] = json!(["cloud_updates_v1", capability]);
    responses[3] = http_ok(health);
    responses.extend([
        lease_acquire_response(),
        http_ok(health_body(2)),
        lease_finish_response("verified"),
    ]);
    *host.http_responses.lock().unwrap() = responses.into();
    let result = block_on(crate::managed::dispatch(
        &host,
        "apply",
        json!({"id":"worker","background":false}),
    ))
    .unwrap();
    assert_eq!(result["outcome"], "applied", "{result}");
    let requests = finish_requests(&host);
    assert_eq!(requests[0]["pause_active"], true);
    assert!(requests[1].get("pause_active").is_none());
}

#[test]
fn lease_overlay_exposes_controls_only_during_grace() {
    let host = with_config();
    set_config(&host, cloud_config());
    for phase in ["pausing", "updating", "resuming"] {
        let state = crate::rollout::DeployLeaseState {
            active_pause_phase: Some(phase.into()),
            progress: Some(format!("{phase} progress")),
            ..Default::default()
        };
        block_on(crate::rollout::save_deploy_lease(&host, &state)).unwrap();
        let list = block_on(crate::managed::dispatch(
            &host,
            "list",
            json!({"cached_only":true}),
        ))
        .unwrap();
        assert_eq!(list[0]["active_pause_phase"], phase);
        assert_eq!(list[0]["can_force_pause"], phase == "pausing");
        assert_eq!(list[0]["can_cancel"], phase == "pausing");
        assert_eq!(list[0]["message"], format!("{phase} progress"));
    }
}

#[test]
fn cancelled_worker_pause_returns_skipped_without_failing() {
    let (sums, index, archive) = lease_bundle();
    let host = with_shell(vec![identity_response(), shell_ok(""), shell_ok("1.2.0")]);
    let mut cfg = cloud_config();
    let capability = "pause_resume_updates_v1";
    cfg.observed
        .as_mut()
        .unwrap()
        .capabilities
        .push(capability.into());
    set_config(&host, cfg);
    let mut responses = update_prefix(&sums, &index, &archive);
    let mut health: Value = serde_json::from_str(&health_body(1)).unwrap();
    health["capabilities"] = json!(["cloud_updates_v1", capability]);
    responses[3] = http_ok(health);
    responses.push(json!({
        "status": 409,
        "headers": {},
        "body": json!({"error": "update_cancelled", "message": "Update cancelled."}).to_string()
    }));
    *host.http_responses.lock().unwrap() = responses.into();
    let result = block_on(crate::managed::dispatch(
        &host,
        "apply",
        json!({"id": "worker", "background": false}),
    ))
    .unwrap();
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["outcome"], "skipped", "{result}");
}
