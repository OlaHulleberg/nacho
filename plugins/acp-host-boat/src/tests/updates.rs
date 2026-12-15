use super::*;
use nacho_contracts::topics;
use crate::manifest::{CONFIG_KEY, NAMESPACE, UPDATE_SERVICE};
use crate::provision::PROXY_RELEASE_BASE;
use crate::release::{latest, parse_manifest};
use base64::{Engine as _, engine::general_purpose::STANDARD};

fn manifest(build: &str, version: &str) -> Value {
    let name = "nacho-acp-proxy-linux-aarch64";
    let tag = format!("acp-proxy-{build}-1-1");
    let base = PROXY_RELEASE_BASE.trim_end_matches("acp-proxy-latest");
    json!({
        "schema_version":1, "proxy_api":17, "proxy_api_min":15, "version":version,
        "build_id":build, "git_sha":format!("{build}{}", "0".repeat(28)),
        "tag":"acp-proxy-latest", "immutable_tag":tag,
        "artifacts":{"aarch64":{"filename":name,"size":256,
            "sha256":"a".repeat(64),"url":format!("{base}{tag}/{name}")}}
    })
}

fn ensure(host: &FakeHost) {
    block_on(api::dispatch(
        host,
        SERVICE,
        "ensure_endpoint",
        json!({"session_id":""}),
    ))
    .unwrap();
}

fn action(host: &FakeHost, method: &str) -> Result<Value, HostError> {
    block_on(api::dispatch(
        host,
        UPDATE_SERVICE,
        method,
        json!({"id":"proxy"}),
    ))
}

fn fetch_count(host: &FakeHost) -> usize {
    host.http_log
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, url, _)| url.ends_with("/manifest.json"))
        .count()
}

fn complete(host: &FakeHost, build: &str, version: &str) {
    let mut live = identity();
    live["build_id"] = json!(build);
    live["version"] = json!(version);
    live["instance_generation"] = json!(build);
    host.vm_cmd_responses
        .lock()
        .unwrap()
        .push(json!({"exitCode":0,"stdout":live.to_string()}));
    *host.health_override.lock().unwrap() = Some(live);
}

#[test]
fn cached_endpoint_rechecks_rebuilds_and_skips_current_release() {
    let host = FakeHost::default();
    let uninstalled = action(&host, "list").unwrap();
    assert_eq!(uninstalled[0]["auto_update"], false);
    assert_eq!(uninstalled[0]["can_apply"], false);
    assert_eq!(fetch_count(&host), 0);
    ensure(&host);
    ensure(&host);
    assert_eq!(fetch_count(&host), 1);
    let release = manifest("abcd12345678", "0.1.1");
    *host.release.lock().unwrap() = Some(release.clone());
    action(&host, "check").unwrap();
    let item = &action(&host, "list").unwrap()[0];
    assert_eq!(item["status"], "available");
    assert_eq!(item["current_build_id"], "abc123");
    assert_eq!(item["latest_build_id"], "abcd12345678");
    assert_eq!(item["auto_update"], true);
    assert_eq!(host.vm_commands.lock().unwrap().len(), 1);
    complete(&host, "abcd12345678", "0.1.1");
    ensure(&host);
    ensure(&host);
    assert_eq!(fetch_count(&host), 2);
    assert_eq!(host.vm_commands.lock().unwrap().len(), 2);
    assert_eq!(action(&host, "list").unwrap()[0]["status"], "current");
    let log = host.http_log.lock().unwrap();
    let (_, _, Some(body)) = log
        .iter()
        .rev()
        .find(|(_, url, _)| url.ends_with("/commands"))
        .unwrap()
    else {
        panic!("no deployment command");
    };
    let spec: Value =
        serde_json::from_str(body["env"]["NACHO_ACP_DEPLOY"].as_str().unwrap()).unwrap();
    assert_eq!(spec["release"], release);
}

#[test]
fn forced_check_and_apply_advance_version_without_downgrade_or_offline_restart() {
    let host = FakeHost::default();
    ensure(&host);
    *host.release.lock().unwrap() = Some(manifest("abcdef123456", "0.1.3"));
    action(&host, "check").unwrap();
    complete(&host, "abcdef123456", "0.1.3");
    assert_eq!(action(&host, "apply").unwrap()["ok"], true);
    assert_eq!(
        action(&host, "list").unwrap()[0]["current_version"],
        "0.1.3"
    );
    *host.release.lock().unwrap() = Some(manifest("feed12345678", "0.1.2"));
    action(&host, "check").unwrap();
    ensure(&host);
    *host.release.lock().unwrap() = None;
    assert!(action(&host, "check").is_err());
    ensure(&host);
    assert_eq!(host.vm_commands.lock().unwrap().len(), 2);
    assert_eq!(fetch_count(&host), 5);
}

#[test]
fn ignores_invalid_release_and_respects_explicit_overrides() {
    let host = FakeHost::default();
    ensure(&host);
    let mut bad = manifest("abcd12345678", "0.1.3");
    bad["artifacts"]["aarch64"]["url"] = json!("https://example.com/asset");
    *host.release.lock().unwrap() = Some(bad);
    assert!(action(&host, "check").is_err());
    for cfg in [
        json!({"proxy_binary_url":"https://example.com/asset"}),
        json!({"proxy_binary_sha256":"b".repeat(64)}),
        json!({"proxy_checksums_url":"https://example.com/sums"}),
    ] {
        host.kv
            .lock()
            .unwrap()
            .insert((NAMESPACE.into(), CONFIG_KEY.into()), cfg);
        let item = &action(&host, "list").unwrap()[0];
        assert_eq!(item["status"], "pinned");
        assert_eq!(item["auto_update"], false);
        assert_eq!(item["can_apply"], false);
        assert!(action(&host, "check").is_err());
        assert!(action(&host, "apply").is_err());
    }
    assert_eq!(fetch_count(&host), 2);
}

fn response(content_type: &str, body: String) -> HttpResponse {
    HttpResponse {
        status: 200,
        headers: BTreeMap::from([("CoNtEnT-TyPe".into(), content_type.into())]),
        body,
    }
}

#[test]
fn parses_binary_and_plain_release_manifests() {
    let release = manifest("abcdef123456", "0.1.3");
    let raw = release.to_string();
    for ct in [
        "Application/Octet-Stream; charset=utf-8",
        "application/wasm",
    ] {
        let parsed = parse_manifest(response(ct, STANDARD.encode(&raw))).unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap(), release);
    }
    for ct in ["application/json", "text/plain"] {
        let parsed = parse_manifest(response(ct, raw.clone())).unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap(), release);
    }
}

#[test]
fn limits_encoded_and_decoded_manifest_bytes_and_rejects_invalid_encoding() {
    let binary = |body| response("application/octet-stream", body);
    let mut raw = manifest("abcdef123456", "0.1.3").to_string();
    raw.extend(std::iter::repeat_n(' ', 65_536 - raw.len()));
    let encoded = STANDARD.encode(&raw);
    assert!(encoded.len() > 65_536 && encoded.len() <= 131_072);
    assert!(parse_manifest(binary(encoded)).is_some());
    assert!(parse_manifest(binary(STANDARD.encode(format!("{raw} ")))).is_none());
    assert!(parse_manifest(response("text/plain", format!("{raw} "))).is_none());
    assert!(parse_manifest(binary("A".repeat(131_076))).is_none());
    assert!(parse_manifest(binary("%%invalid%%".into())).is_none());
    assert!(parse_manifest(binary(STANDARD.encode([0xff]))).is_none());
}

#[test]
fn failed_refresh_retries_immediately_and_preserves_the_last_success() {
    let host = FakeHost::default();
    let key = (NAMESPACE.to_owned(), "proxy_release_v1".to_owned());
    assert!(block_on(latest(&host, false)).is_none());
    assert!(!host.kv.lock().unwrap().contains_key(&key));
    let legacy = json!({"checked_ms":crate::lease::now_epoch_ms(), "release":null});
    host.kv.lock().unwrap().insert(key.clone(), legacy);
    *host.release.lock().unwrap() = Some(manifest("abcdef123456", "0.1.3"));
    let next = block_on(latest(&host, false)).unwrap();
    assert_eq!(next.build_id, "abcdef123456");
    let cached = host.kv.lock().unwrap()[&key].clone();
    *host.release.lock().unwrap() = None;
    assert!(block_on(latest(&host, true)).is_none());
    assert_eq!(host.kv.lock().unwrap()[&key], cached);
    assert_eq!(
        block_on(latest(&host, false)).unwrap().build_id,
        next.build_id
    );
    assert_eq!(fetch_count(&host), 3);
}

fn background(host: &FakeHost, method: &str) -> Value {
    block_on(api::dispatch(
        host,
        UPDATE_SERVICE,
        method,
        json!({"id":"proxy","background":true}),
    ))
    .unwrap()
}

#[test]
fn inactive_background_check_and_apply_never_wake_or_probe_the_vm() {
    let host = FakeHost::default();
    ensure(&host);
    host.http_log.lock().unwrap().clear();
    *host.last_health_timeout_ms.lock().unwrap() = None;
    for state in ["sleeping", "stopped", "archived"] {
        for method in ["check", "apply"] {
            host.acp_state_sequence.lock().unwrap().push(state.into());
            assert_eq!(background(&host, method)["outcome"], "skipped");
        }
    }
    assert!(host.last_health_timeout_ms.lock().unwrap().is_none());
    assert!(
        host.http_log
            .lock()
            .unwrap()
            .iter()
            .all(|(method, _, _)| method == "GET")
    );
    assert_eq!(*host.resumed.lock().unwrap(), 0);
    assert!(!*host.stopped.lock().unwrap());
}

#[test]
fn active_background_apply_defers_live_identity_and_never_restarts_on_timeout() {
    let host = FakeHost::default();
    ensure(&host);
    *host.release.lock().unwrap() = Some(manifest("abcdef123456", "0.1.3"));
    host.vm_cmd_responses
        .lock()
        .unwrap()
        .push(json!({"exitCode":75}));
    assert_eq!(background(&host, "apply")["outcome"], "deferred_busy");
    *host.fail_first_cmd_504.lock().unwrap() = true;
    assert_eq!(background(&host, "apply")["outcome"], "failed");
    assert_eq!(*host.resumed.lock().unwrap(), 0);
    assert!(!*host.stopped.lock().unwrap());
    assert_eq!(host.vm_commands.lock().unwrap().len(), 3);
}

#[test]
fn rollback_aborts_only_a_successful_drain() {
    let code = concat!(
        "import http.client, sys, atexit\nspec = dict(defer_if_busy=True)\n",
        "from unittest.mock import Mock\n",
        "request = Mock()\n",
        include_str!("../drain.py"),
        r#"
http.client.HTTPConnection = Mock()
proxy_request.return_value = 409
try:
    request(1, "test", drain=True)
except SystemExit as error:
    assert error.code == 75
else:
    raise AssertionError("expected deferral")
atexit._run_exitfuncs()
http.client.HTTPConnection.assert_not_called()
proxy_request.return_value = 204
assert request(1, "test", drain=True) == 204
atexit._run_exitfuncs()
http.client.HTTPConnection.return_value.request.assert_called_once_with(
    "POST", "/v1/drain/abort", headers={"Authorization": "Bearer test"})
"#
    );
    assert!(
        std::process::Command::new("python3")
            .args(["-I", "-c", code])
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn stale_release_cache_does_not_block_warm_wake() {
    let host = FakeHost::default();
    ensure(&host);
    let _ = block_on(api::dispatch(&host, SERVICE, "sleep", Value::Null)).unwrap();
    let key = (NAMESPACE.to_owned(), "proxy_release_v1".to_owned());
    host.kv.lock().unwrap().insert(
        key,
        json!({"checked_ms": 1, "release": manifest("abc123000000", "0.1.0")}),
    );
    *host.acp_state_sequence.lock().unwrap() = vec!["archived".to_owned()];
    *host.resume_sandbox_body.lock().unwrap() = Some(json!({
        "ok": true,
        "sandbox": {
            "id": "bx_acp_1",
            "state": "ready",
            "archiveAfter": "2099-01-01T00:00:00Z"
        }
    }));
    host.http_log.lock().unwrap().clear();
    ensure(&host);
    assert_eq!(fetch_count(&host), 0);
}

#[test]
fn release_cache_sends_etag_and_reuses_validated_release_on_304() {
    let host = FakeHost::default();
    *host.release.lock().unwrap() = Some(manifest("abcdef123456", "0.1.3"));
    *host.release_etag.lock().unwrap() = Some("\"rel-1\"".into());
    let first = block_on(latest(&host, true)).unwrap();
    assert_eq!(first.build_id, "abcdef123456");
    *host.release.lock().unwrap() = None;
    let second = block_on(latest(&host, true)).unwrap();
    assert_eq!(second.build_id, "abcdef123456");
    assert_eq!(
        *host.manifest_if_none_match.lock().unwrap(),
        vec![None, Some("\"rel-1\"".to_owned())]
    );
    assert_eq!(fetch_count(&host), 2);
}

#[test]
fn foreground_check_skips_probe_when_asleep_and_uses_bounded_parallel_probe_when_awake() {
    let host = FakeHost::default();
    ensure(&host);
    *host.release.lock().unwrap() = Some(manifest("abcdef123456", "0.1.3"));
    *host.release_etag.lock().unwrap() = Some("\"rel-2\"".into());
    *host.health_calls.lock().unwrap() = 0;
    *host.last_health_timeout_ms.lock().unwrap() = None;

    let awake = block_on(api::dispatch(
        &host,
        UPDATE_SERVICE,
        "check",
        json!({"id": "*", "ids": ["proxy"]}),
    ))
    .unwrap();
    assert_eq!(awake["ok"], true);
    assert_eq!(awake["outcome"], "applied");
    assert_eq!(*host.health_calls.lock().unwrap(), 1);
    assert_eq!(*host.last_health_timeout_ms.lock().unwrap(), Some(1_200));

    let state_key = (NAMESPACE.to_owned(), crate::manifest::STATE_KEY.to_owned());
    host.kv.lock().unwrap().get_mut(&state_key).unwrap()["archive_after_ms"] = json!(1);
    *host.health_calls.lock().unwrap() = 0;
    *host.last_health_timeout_ms.lock().unwrap() = None;

    let asleep = action(&host, "check").unwrap();
    assert_eq!(asleep["ok"], true);
    assert_eq!(asleep["outcome"], "applied");
    assert_eq!(*host.health_calls.lock().unwrap(), 0);
    assert_eq!(*host.last_health_timeout_ms.lock().unwrap(), None);
}

#[test]
fn background_check_respects_release_ttl_cache() {
    let host = FakeHost::default();
    ensure(&host);
    let baseline = fetch_count(&host);
    let cached_release = manifest("abcd12345678", "0.1.3");
    let cache = json!({
        "checked_ms": crate::lease::now_epoch_ms(),
        "release": cached_release
    });
    host.kv.lock().unwrap().insert(
        (NAMESPACE.to_owned(), "proxy_release_v1".to_owned()),
        cache,
    );
    *host.release.lock().unwrap() = Some(manifest("fedcba654321", "0.1.4"));

    let background_result = background(&host, "check");
    assert_eq!(background_result["ok"], true);
    assert_eq!(fetch_count(&host), baseline);

    action(&host, "check").unwrap();
    assert_eq!(fetch_count(&host), baseline + 1);
}

#[test]
fn cloud_managed_list_forwards_directly_without_local_cache() {
    let host = FakeHost::default();
    host.kv
        .lock()
        .unwrap()
        .insert(("runtimes".to_owned(), "default".to_owned()), json!("remote"));
    *host.pool_response.lock().unwrap() = json!([{ "id": "worker" }]);
    let first = block_on(api::dispatch(
        &host,
        UPDATE_SERVICE,
        "list",
        json!({"cached_only": true}),
    ))
    .unwrap();
    assert_eq!(first, json!([{ "id": "worker" }]));
    *host.pool_response.lock().unwrap() = json!([{ "id": "worker", "status": "available" }]);
    let second = block_on(api::dispatch(
        &host,
        UPDATE_SERVICE,
        "list",
        json!({"cached_only": true}),
    ))
    .unwrap();
    assert_eq!(second, json!([{ "id": "worker", "status": "available" }]));
    block_on(api::dispatch(
        &host,
        UPDATE_SERVICE,
        "set_policy",
        json!({"id": "harness", "enabled": true}),
    ))
    .unwrap();
    let requests = host.pool_requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0]["service"], UPDATE_SERVICE);
    assert_eq!(requests[0]["method"], "list");
    assert_eq!(requests[0]["input"]["cached_only"], true);
    assert_eq!(requests[2]["method"], "set_policy");
    assert!(
        !host
            .kv
            .lock()
            .unwrap()
            .keys()
            .any(|(ns, key)| ns == NAMESPACE && key.starts_with("cloud_managed_list"))
    );
}

fn host_reset_events(host: &FakeHost) -> Vec<Value> {
    host.emitted
        .lock()
        .unwrap()
        .iter()
        .filter(|(topic, _)| topic == topics::UI_UPDATED)
        .map(|(_, data)| data.clone())
        .filter(|data| data["host_reset"] == true)
        .collect()
}

#[test]
fn reset_vm_emits_host_reset_event() {
    let host = FakeHost::default();
    let result: Value = serde_json::from_value(
        block_on(api::dispatch(&host, SERVICE, "reset_vm", Value::Null)).unwrap(),
    )
    .unwrap();
    assert_eq!(result["ok"], true);
    let events = host_reset_events(&host);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["kind"], "acp_remote");
    assert_eq!(events[0]["host_id"], "boat");
}

#[test]
fn backup_restore_emits_host_reset_event() {
    let host = FakeHost::default();
    let cfg = nacho_boat_client::Connection {
        api_key: "boat_shared_key".into(),
        deployment_id: Some("test".into()),
        ..Default::default()
    };
    let scope = block_on(nacho_boat_client::ownership::Scope::new(&host, &cfg, None)).unwrap();
    let mut labels = scope.labels().clone();
    labels["nacho_backup"] = json!("true");
    labels["nacho_pinned"] = json!("true");
    labels["nacho_source_vm"] = json!("bx_source");
    let name = "backup-1";
    let created_at = "2026-01-01T00:00:00Z";
    host.saved_snapshots.lock().unwrap().insert(
        name.to_owned(),
        json!({
            "name": name,
            "status": "ready",
            "createdAt": created_at,
            "sourceSandboxId": "bx_source",
            "snapshotId": "snap-1"
        }),
    );
    let backup = json!({
        "labels": labels,
        "name": name,
        "source": "bx_source",
        "created_at": created_at,
        "snapshot_id": "snap-1"
    });
    let backup_key = format!(
        "backup:{}:{name}",
        nacho_boat_client::ownership::digest(cfg.api_base.trim_end_matches('/'))
    );
    block_on(crate::store::put(&host, "boat_lifecycle", &backup_key, &backup)).unwrap();

    let result: Value = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            SERVICE,
            "restore_saved_snapshot",
            json!({"name": name}),
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(result["ok"], true);
    let events = host_reset_events(&host);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["kind"], "acp_remote");
    assert_eq!(events[0]["host_id"], "boat");
}
