use super::*;
use crate::manifest::{CONFIG_KEY, NAMESPACE, UPDATE_SERVICE};
use crate::provision::PROXY_RELEASE_BASE;

fn manifest(build: &str, version: &str) -> Value {
    let name = "nacho-acp-proxy-linux-aarch64";
    let tag = format!("acp-proxy-{build}-1-1");
    let base = PROXY_RELEASE_BASE.trim_end_matches("acp-proxy-latest");
    json!({
        "schema_version":1, "proxy_api":16, "proxy_api_min":15, "version":version,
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
    assert_eq!(fetch_count(&host), 4);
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
        assert_eq!(item["can_apply"], false);
        assert!(action(&host, "check").is_err());
        assert!(action(&host, "apply").is_err());
    }
    assert_eq!(fetch_count(&host), 2);
}
