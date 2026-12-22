#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::acp_remote::{
    AcpHostEndpoint, AcpHostReadiness, EnsureAcpEndpointReq, RegisterAcpHostReq,
};
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture, block_on, encode};
use crate::manifest::SERVICE;

#[cfg(feature = "native")]
mod lifecycle;
#[path = "../../boat-client/tests/support/mod.rs"]
mod support;
mod updates;
mod onboarding;

#[derive(Default)]
struct FakeHost {
    logs: support::Logs,
    release: Mutex<Option<Value>>,
    release_etag: Mutex<Option<String>>,
    manifest_if_none_match: Mutex<Vec<Option<String>>>,
    labels: Mutex<Value>,
    kv: Mutex<BTreeMap<(String, String), Value>>,
    registered: Mutex<Vec<RegisterAcpHostReq>>,
    stopped: Mutex<bool>,
    resumed: Mutex<usize>,
    listed_sandboxes: Mutex<Vec<Value>>,
    created_count: Mutex<usize>,
    fail_first_cmd_504: Mutex<bool>,
    health_override: Mutex<Option<Value>>,
    last_health_timeout_ms: Mutex<Option<u64>>,
    last_boat_timeout_ms: Mutex<Option<u64>>,
    vm_commands: Mutex<Vec<String>>,
    vm_cmd_responses: Mutex<Vec<Value>>,
    resumed_ids: Mutex<Vec<String>>,
    http_log: Mutex<Vec<(String, String, Option<Value>)>>,
    acp_state_sequence: Mutex<Vec<String>>,
    fail_patch_status: Mutex<Option<u16>>,
    patch_archive_after: Mutex<Option<String>>,
    resume_sandbox_body: Mutex<Option<Value>>,
    health_calls: Mutex<usize>,
    emitted: Mutex<Vec<(String, Value)>>,
    pool_requests: Mutex<Vec<Value>>,
    pool_response: Mutex<Value>,
    saved_snapshots: Mutex<BTreeMap<String, Value>>,
}

fn identity() -> Value {
    json!({"ok": true, "proxy_api": crate::provision::MIN_PROXY_API,
        "version": "0.1.1", "build_id": "abc123", "instance_generation": "boot1"})
}

#[test]
fn proxy_identity_requires_api_17() {
    let mut health = identity();
    health["proxy_api"] = json!(16);
    assert!(crate::provision::Identity::parse(&health.to_string()).is_none());
    health["proxy_api"] = json!(17);
    assert!(crate::provision::Identity::parse(&health.to_string()).is_some());
}

impl FakeHost {
    fn seed_owned(&self, id: &str) {
        let cfg = nacho_boat_client::Connection {
            api_key: "boat_shared_key".into(),
            deployment_id: Some("test".into()),
            ..Default::default()
        };
        let scope = block_on(nacho_boat_client::ownership::Scope::new(self, &cfg, None)).unwrap();
        *self.labels.lock().unwrap() = scope.labels().clone();
        self.listed_sandboxes
            .lock()
            .unwrap()
            .push(json!({"id":id,"labels":scope.labels()}));
    }

    fn handle_health_probe(&self, req: &HttpRequest) -> Result<Value, HostError> {
        *self.health_calls.lock().unwrap() += 1;
        *self.last_health_timeout_ms.lock().unwrap() = req.timeout_ms;
        assert!(req.headers["authorization"].starts_with("Bearer "));
        if req.url.contains("stale.on.boat.dev") {
            return Err(HostError::new("http", "operation timed out"));
        }
        encode(&HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: self
                .health_override
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(identity)
                .to_string(),
        })
    }

    fn record_vm_command(&self, req: &HttpRequest) {
        if let Some(cmd) = req
            .body
            .as_deref()
            .and_then(|b| serde_json::from_str::<Value>(b).ok())
            .and_then(|v| v.get("command").and_then(Value::as_str).map(str::to_owned))
        {
            self.vm_commands.lock().unwrap().push(cmd);
        }
    }

    fn next_vm_cmd_response(&self) -> Value {
        let mut queue = self.vm_cmd_responses.lock().unwrap();
        if !queue.is_empty() {
            return queue.remove(0);
        }
        json!({ "ok": true, "exitCode": 0, "stdout": identity().to_string(), "stderr": "" })
    }

    fn handle_http(&self, input: Value) -> Result<Value, HostError> {
        let req: HttpRequest = serde_json::from_value(input).unwrap();
        if req.url.ends_with("/health") {
            return self.handle_health_probe(&req);
        }
        *self.last_boat_timeout_ms.lock().unwrap() = req.timeout_ms;
        let parsed_body = req
            .body
            .as_deref()
            .and_then(|b| serde_json::from_str::<Value>(b).ok());
        self.http_log
            .lock()
            .unwrap()
            .push((req.method.clone(), req.url.clone(), parsed_body));
        if req.method == "PATCH"
            && let Some(status) = *self.fail_patch_status.lock().unwrap()
        {
            return encode(&HttpResponse {
                status,
                headers: BTreeMap::new(),
                body: json!({
                    "ok": false,
                    "status": status,
                    "message": "lease renewal rejected"
                })
                .to_string(),
            });
        }
        if req.url.ends_with("/commands") {
            self.record_vm_command(&req);
            let mut fail_once = self.fail_first_cmd_504.lock().unwrap();
            if *fail_once {
                *fail_once = false;
                return encode(&HttpResponse {
                    status: 504,
                    headers: BTreeMap::new(),
                    body: json!({
                        "ok": false,
                        "status": 504,
                        "code": "sandbox_unresponsive",
                        "message": "Sandbox did not answer."
                    })
                    .to_string(),
                });
            }
        }
        if req.url.ends_with("/manifest.json") {
            return self.handle_manifest_request(&req);
        }
        let mut body = self.route_boat_request(&req);
        if let Some(row) = body.get_mut("sandbox") {
            row["labels"] = self.labels.lock().unwrap().clone();
        }
        encode(&HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: body.to_string(),
        })
    }

    fn next_acp_state(&self) -> String {
        let mut seq = self.acp_state_sequence.lock().unwrap();
        if !seq.is_empty() {
            return seq.remove(0);
        }
        "ready".to_owned()
    }

    fn is_resumed(&self, id: &str) -> bool {
        self.resumed_ids
            .lock()
            .unwrap()
            .iter()
            .any(|item| item == id)
    }

    fn route_sandbox_get(&self, url: &str) -> Value {
        if let Some(name) = url
            .split_once("/saved-snapshots/")
            .map(|(_, rest)| rest.trim_matches('/'))
            .filter(|rest| !rest.is_empty() && !rest.contains('/'))
        {
            let snapshot = self
                .saved_snapshots
                .lock()
                .unwrap()
                .get(name)
                .cloned()
                .unwrap_or(Value::Null);
            return json!({ "ok": true, "snapshot": snapshot });
        }
        if url.ends_with("/snapshots") || url.ends_with("/saved-snapshots") {
            return json!({"snapshots": []});
        }
        if url.ends_with("/sandboxes") {
            return json!({ "ok": true, "sandboxes": self.listed_sandboxes.lock().unwrap().clone() });
        }
        if url.contains("/sandboxes/bx_archived_1") {
            let state = if self.is_resumed("bx_archived_1") {
                "ready"
            } else {
                "archived"
            };
            return json!({ "ok": true, "sandbox": { "id": "bx_archived_1", "state": state } });
        }
        if url.contains("/sandboxes/bx_existing_auth") {
            let state = if self.is_resumed("bx_existing_auth") {
                "ready"
            } else {
                "stopped"
            };
            return json!({ "ok": true, "sandbox": { "id": "bx_existing_auth", "state": state } });
        }
        let state = self.next_acp_state();
        json!({ "ok": true, "sandbox": { "id": "bx_acp_1", "state": state } })
    }

    fn route_sandbox_patch(&self, id: &str) -> Value {
        let mut sandbox = json!({ "id": id, "state": "ready" });
        if let Some(ts) = self.patch_archive_after.lock().unwrap().clone()
            && let Some(obj) = sandbox.as_object_mut()
        {
            obj.insert("archiveAfter".to_owned(), Value::String(ts));
        }
        json!({ "ok": true, "sandbox": sandbox })
    }

    fn handle_manifest_request(&self, req: &HttpRequest) -> Result<Value, HostError> {
        assert!(!req.headers.contains_key("authorization"));
        let sent_etag = req
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("if-none-match"))
            .map(|(_, v)| v.clone());
        self.manifest_if_none_match.lock().unwrap().push(sent_etag.clone());
        let etag = self.release_etag.lock().unwrap().clone();
        if let (Some(sent), Some(current)) = (&sent_etag, &etag)
            && sent == current
        {
            return encode(&HttpResponse {
                status: 304,
                headers: BTreeMap::from([("etag".into(), current.clone())]),
                body: String::new(),
            });
        }
        let mut headers = BTreeMap::new();
        if let Some(current) = etag {
            headers.insert("etag".into(), current);
        }
        let body = self.release.lock().unwrap().clone().unwrap_or(Value::Null);
        encode(&HttpResponse {
            status: 200,
            headers,
            body: body.to_string(),
        })
    }

    fn route_boat_request(&self, req: &HttpRequest) -> Value {
        if req.url.ends_with("/manifest.json") {
            assert!(!req.headers.contains_key("authorization"));
            return self.release.lock().unwrap().clone().unwrap_or(Value::Null);
        }
        if req.method == "GET" {
            return self.route_sandbox_get(&req.url);
        }
        if req.method == "PATCH" && req.url.contains("/sandboxes/") {
            return self.route_sandbox_patch(req.url.rsplit('/').next().unwrap());
        }
        if req.method == "POST" && req.url.ends_with("/sandboxes") {
            let payload: Value = serde_json::from_str(req.body.as_deref().unwrap_or("{}")).unwrap();
            assert_eq!(payload["name"], json!("Nacho ACP Proxy"));
            *self.labels.lock().unwrap() = payload["labels"].clone();
            *self.created_count.lock().unwrap() += 1;
            let state = self.next_acp_state();
            return json!({ "ok": true, "sandbox": { "id": "bx_acp_1", "state": state } });
        }
        if req.url.ends_with("/host") {
            let payload: Value = serde_json::from_str(req.body.as_deref().unwrap_or("{}")).unwrap();
            assert_eq!(payload["public"], json!(true));
            return json!({
                "ok": true,
                "url": "https://bx-acp-1-7430.on.boat.dev",
                "isProtected": false
            });
        }
        if req.url.ends_with("/stop") {
            *self.stopped.lock().unwrap() = true;
            return json!({ "ok": true });
        }
        if req.url.ends_with("/resume") {
            *self.resumed.lock().unwrap() += 1;
            if let Some(id) = req
                .url
                .strip_suffix("/resume")
                .and_then(|u| u.rsplit('/').next())
            {
                self.resumed_ids.lock().unwrap().push(id.to_owned());
            }
            if let Some(body) = self.resume_sandbox_body.lock().unwrap().clone() {
                return body;
            }
            return json!({ "ok": true });
        }
        if req.url.ends_with("/commands") {
            return self.next_vm_cmd_response();
        }
        json!({ "ok": true })
    }
}

impl Host for FakeHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let out = match (service, method) {
            (services::STORAGE, "log_read" | "log_append") => self.logs.call(method, input),
            (services::STORAGE, "kv_get") => {
                let req: KvGetReq = serde_json::from_value(input).unwrap();
                if req.namespace == nacho_boat_client::CONNECTION_NAMESPACE {
                    return Box::pin(async {
                        Ok(json!({"value":{"api_key":"boat_shared_key","deployment_id":"test"}}))
                    });
                }
                let value = self
                    .kv
                    .lock()
                    .unwrap()
                    .get(&(req.namespace, req.key))
                    .cloned();
                encode(&KvGetRes { value })
            }
            (services::STORAGE, "kv_compare_put") => {
                let req: nacho_contracts::storage::KvComparePutReq =
                    serde_json::from_value(input).unwrap();
                let key = (req.write.namespace, req.write.key);
                let mut kv = self.kv.lock().unwrap();
                let matches = kv.get(&key) == req.expected.as_ref();
                if matches {
                    kv.insert(key, req.write.value);
                }
                Ok(json!(matches))
            }
            (services::RUNTIMES, "pool_operation") => {
                self.pool_requests.lock().unwrap().push(input);
                Ok(self.pool_response.lock().unwrap().clone())
            }
            (services::STORAGE, "kv_put") => {
                let req: KvPutReq = serde_json::from_value(input).unwrap();
                self.kv
                    .lock()
                    .unwrap()
                    .insert((req.namespace, req.key), req.value);
                Ok(Value::Null)
            }
            (services::ACP_REMOTE, "register_host") => {
                let req: RegisterAcpHostReq = serde_json::from_value(input).unwrap();
                self.registered.lock().unwrap().push(req);
                Ok(Value::Null)
            }
            (services::HTTP, "request") => self.handle_http(input),
            _ => Err(HostError::new(
                "unknown_method",
                format!("{service}.{method}"),
            )),
        };
        Box::pin(async move { out })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.emitted
            .lock()
            .unwrap()
            .push((topic.to_owned(), data));
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn reuses_boat_key_provisions_and_exposes_private_https_proxy() {
    let host = FakeHost::default();
    block_on(api::mount(&host)).unwrap();
    let reg = host.registered.lock().unwrap().last().unwrap().clone();
    assert_eq!(reg.host.readiness, AcpHostReadiness::Ready);

    let ep: AcpHostEndpoint = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            SERVICE,
            "ensure_endpoint",
            encode(&EnsureAcpEndpointReq {
                session_id: "s1".to_owned(),
                idle_timeout_secs: 600,
                force_refresh: false,
            })
            .unwrap(),
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(ep.endpoint_url, "https://bx-acp-1-7430.on.boat.dev");
    assert!(ep.ephemeral);
    let auth = ep.headers.get("authorization").cloned().unwrap();
    assert!(auth.starts_with("Bearer nacp_"));

    let ep2: AcpHostEndpoint = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            SERVICE,
            "ensure_endpoint",
            encode(&EnsureAcpEndpointReq {
                session_id: "s1".to_owned(),
                idle_timeout_secs: 600,
                force_refresh: false,
            })
            .unwrap(),
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(ep2.headers.get("authorization"), Some(&auth));

    let _ = block_on(api::dispatch(&host, SERVICE, "sleep", Value::Null)).unwrap();
    assert!(*host.stopped.lock().unwrap());
}

#[test]
fn install_script_is_binary_only_with_verified_sha256_and_atomic_swap() {
    let cfg = api::BoatAcpConfig::default();
    let spec = crate::provision::resolve_install_spec(&cfg).unwrap();
    assert_eq!(
        spec.binary_url,
        "https://github.com/OlaHulleberg/nacho/releases/download/acp-proxy-latest/nacho-acp-proxy-linux-{arch}"
    );
    assert_eq!(
        spec.checksums_url.as_deref(),
        Some("https://github.com/OlaHulleberg/nacho/releases/download/acp-proxy-latest/SHA256SUMS")
    );
    assert_eq!(spec.expected_sha256, None);

    let script = crate::provision::DEPLOY_COMMAND;
    for forbidden in [
        "cargo",
        "rustup",
        "apt-get",
        "archive/refs/heads",
        "releases/latest",
        "nacho-install.v",
        "pkill",
    ] {
        assert!(
            !script.to_ascii_lowercase().contains(forbidden),
            "install script must not contain `{forbidden}`"
        );
    }
    for step in [
        "fcntl.flock",
        "hashlib.sha256",
        ".candidate",
        "--version",
        "tmp.replace(link)",
    ] {
        assert!(script.contains(step));
    }
}

#[test]
fn hosted_route_must_match_verified_loopback_even_in_hot_cache() {
    for key in ["version", "build_id", "instance_generation", "proxy_api"] {
        let host = FakeHost::default();
        block_on(api::mount(&host)).unwrap();
        let ensure = |force_refresh: bool| {
            block_on(api::dispatch(
                &host,
                SERVICE,
                "ensure_endpoint",
                json!({"session_id":"s1","idle_timeout_secs":60,"force_refresh":force_refresh}),
            ))
        };
        ensure(false).unwrap();
        let state_key = (
            crate::manifest::NAMESPACE.to_owned(),
            crate::manifest::STATE_KEY.to_owned(),
        );
        {
            let mut kv = host.kv.lock().unwrap();
            let entry = kv.get_mut(&state_key).unwrap();
            entry["verified_at_ms"] = json!(crate::lease::now_epoch_ms().saturating_sub(30_000));
        }
        let mut mismatch = identity();
        mismatch[key] = if key == "proxy_api" {
            json!(99)
        } else {
            json!("other")
        };
        *host.health_override.lock().unwrap() = Some(mismatch);
        assert_eq!(ensure(false).unwrap_err().code, "boat_acp_route");
        *host.health_override.lock().unwrap() = Some(json!({"ok":true, "proxy_api":17}));
        assert_eq!(ensure(false).unwrap_err().code, "boat_acp_route");
        assert_eq!(ensure(true).unwrap_err().code, "boat_acp_route");
    }
}

#[test]
fn custom_url_and_digest_validation() {
    let valid_sha = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let custom_cfg = api::BoatAcpConfig {
        proxy_binary_url: Some("http://127.0.0.1:9000/nacho-acp-proxy-linux-{arch}".to_owned()),
        proxy_binary_sha256: Some(valid_sha.to_ascii_uppercase()),
        ..api::BoatAcpConfig::default()
    };
    let spec = crate::provision::resolve_install_spec(&custom_cfg).unwrap();
    assert_eq!(spec.expected_sha256.as_deref(), Some(valid_sha));
    assert_eq!(spec.checksums_url, None);

    let derived_cfg = api::BoatAcpConfig {
        proxy_binary_url: Some("http://127.0.0.1:9000/bin/nacho-acp-proxy-linux-{arch}".to_owned()),
        ..api::BoatAcpConfig::default()
    };
    let derived = crate::provision::resolve_install_spec(&derived_cfg).unwrap();
    assert_eq!(
        derived.checksums_url.as_deref(),
        Some("http://127.0.0.1:9000/bin/SHA256SUMS")
    );

    let bad_sha_cfg = api::BoatAcpConfig {
        proxy_binary_sha256: Some("not-a-valid-sha".to_owned()),
        ..api::BoatAcpConfig::default()
    };
    assert_eq!(
        crate::provision::resolve_install_spec(&bad_sha_cfg)
            .unwrap_err()
            .code,
        "boat_acp_install_config"
    );

    let bad_url_cfg = api::BoatAcpConfig {
        proxy_binary_url: Some("https://example.test/bin;rm -rf /".to_owned()),
        ..api::BoatAcpConfig::default()
    };
    assert_eq!(
        crate::provision::resolve_install_spec(&bad_url_cfg)
            .unwrap_err()
            .code,
        "boat_acp_install_config"
    );
}

#[test]
fn recovers_from_504_unresponsive() {
    let host = FakeHost::default();
    let err = nacho_boat_client::http::map_http_error(
        504,
        r#"{"ok":false,"status":504,"code":"sandbox_unresponsive","message":"Sandbox did not answer."}"#,
    );
    assert_eq!(err.code, "boat_sandbox_unresponsive");
    assert_eq!(err.message, "Boat API HTTP 504: Sandbox did not answer.");

    *host.fail_first_cmd_504.lock().unwrap() = true;
    block_on(api::mount(&host)).unwrap();
    let ep: AcpHostEndpoint = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            SERVICE,
            "ensure_endpoint",
            encode(&EnsureAcpEndpointReq {
                session_id: "s504".to_owned(),
                idle_timeout_secs: 300,
                force_refresh: false,
            })
            .unwrap(),
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(ep.endpoint_url, "https://bx-acp-1-7430.on.boat.dev");
    assert!(*host.stopped.lock().unwrap());
    assert_eq!(*host.resumed.lock().unwrap(), 1);
}

#[test]
fn outdated_probe_triggers_binary_upgrade_and_propagates_install_error() {
    let host = FakeHost::default();
    *host.vm_cmd_responses.lock().unwrap() = vec![json!({
        "ok": true,
        "exitCode": 1,
        "stdout": "",
        "stderr": "error: SHA-256 mismatch for nacho-acp-proxy-linux-x86_64\n"
    })];
    block_on(api::mount(&host)).unwrap();
    let err = block_on(api::dispatch(
        &host,
        SERVICE,
        "ensure_endpoint",
        encode(&EnsureAcpEndpointReq {
            session_id: "s-bad-sha".to_owned(),
            idle_timeout_secs: 300,
            force_refresh: false,
        })
        .unwrap(),
    ))
    .unwrap_err();
    assert_eq!(err.code, "boat_acp_install");
    assert!(err.message.contains("SHA-256 mismatch"));
}

#[test]
fn name_only_match_is_not_owned() {
    let fresh = FakeHost::default();
    fresh.listed_sandboxes.lock().unwrap().push(json!({
        "id": "bx_existing_auth",
        "name": "Nacho ACP Proxy",
        "state": "stopped"
    }));
    block_on(api::mount(&fresh)).unwrap();
    let _ = block_on(api::dispatch(
        &fresh,
        SERVICE,
        "ensure_endpoint",
        encode(&EnsureAcpEndpointReq {
            session_id: "s3".to_owned(),
            idle_timeout_secs: 300,
            force_refresh: false,
        })
        .unwrap(),
    ))
    .unwrap();
    assert_eq!(*fresh.created_count.lock().unwrap(), 1);
    assert_eq!(*fresh.resumed.lock().unwrap(), 0);
}

#[test]
fn cached_url_probe_uses_4s_timeout_and_auto_resumes_when_unreachable() {
    let host = FakeHost::default();
    block_on(api::mount(&host)).unwrap();
    host.kv.lock().unwrap().insert(
        (
            crate::manifest::NAMESPACE.to_owned(),
            crate::manifest::STATE_KEY.to_owned(),
        ),
        json!({
            "sandbox_id": "bx_archived_1",
            "endpoint_url": "https://stale.on.boat.dev",
            "identity": identity(),
            "verified_at_ms": 1
        }),
    );
    host.seed_owned("bx_archived_1");
    let ep: AcpHostEndpoint = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            SERVICE,
            "ensure_endpoint",
            encode(&EnsureAcpEndpointReq {
                session_id: "s-heal".to_owned(),
                idle_timeout_secs: 300,
                force_refresh: false,
            })
            .unwrap(),
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(*host.last_health_timeout_ms.lock().unwrap(), Some(4_000));
    assert_eq!(ep.endpoint_url, "https://bx-acp-1-7430.on.boat.dev");
    assert_eq!(*host.resumed.lock().unwrap(), 1);
}

#[test]
fn force_refresh_rechecks_proxy_and_skips_synthetic_loop_status() {
    let host = FakeHost::default();
    block_on(api::mount(&host)).unwrap();
    let _ = block_on(api::dispatch(
        &host,
        SERVICE,
        "ensure_endpoint",
        encode(&EnsureAcpEndpointReq {
            session_id: "list-models".to_owned(),
            idle_timeout_secs: 300,
            force_refresh: true,
        })
        .unwrap(),
    ))
    .unwrap();
    assert!(
        !host
            .kv
            .lock()
            .unwrap()
            .contains_key(&("loop_status".to_owned(), "list-models".to_owned()))
    );
    assert!(host.last_boat_timeout_ms.lock().unwrap().is_some());
    let cmds = host.vm_commands.lock().unwrap().clone();
    assert_eq!(cmds, vec![crate::provision::DEPLOY_COMMAND]);
    assert!(!cmds[0].contains("nacp_"));
}

#[test]
fn iso_timestamp_and_shorter_grant_renewal_schedule() {
    use crate::lease::{
        LeaseGrant, LeasePolicy, next_renewal_delay_ms, parse_iso_epoch_ms, verify_lease_response,
    };

    assert_eq!(parse_iso_epoch_ms("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(parse_iso_epoch_ms("1970-01-01T00:01:00.25Z"), Some(60_250));
    assert_eq!(parse_iso_epoch_ms("1970-01-01T02:00:00+02:00"), Some(0));
    assert_eq!(parse_iso_epoch_ms("not-a-timestamp"), None);

    let cfg = api::BoatAcpConfig::default();
    let policy = LeasePolicy::from_config(&cfg);
    assert_eq!(policy.active_ttl_secs(60), 900);
    assert_eq!(policy.renew_interval_ms, 60_000);
    assert_eq!(policy.ready_poll_interval_ms, 200);
    assert_eq!(policy.ready_timeout_ms, 90_000);

    let now_ms = 1_700_000_000_000_u64;
    let short_grant = LeaseGrant {
        archive_after: None,
        archive_after_ms: Some(now_ms + 90_000),
        granted_window_ms: 90_000,
        effective_deadline_ms: now_ms + 90_000,
    };
    assert_eq!(next_renewal_delay_ms(&short_grant, &policy, now_ms), 45_000);

    let full_grant = LeaseGrant {
        archive_after: None,
        archive_after_ms: Some(now_ms + 300_000),
        granted_window_ms: 300_000,
        effective_deadline_ms: now_ms + 300_000,
    };
    assert_eq!(next_renewal_delay_ms(&full_grant, &policy, now_ms), 60_000);

    let expired = verify_lease_response(
        "bx_1",
        &json!({ "sandbox": { "id": "bx_1", "state": "ready", "archiveAfter": "2020-01-01T00:00:00Z" } }),
        300,
        now_ms,
    )
    .unwrap_err();
    assert_eq!(expired.code, "boat_lease_expired");

    let denied = verify_lease_response(
        "bx_1",
        &json!({ "sandbox": { "id": "bx_1", "state": "archived" } }),
        300,
        now_ms,
    )
    .unwrap_err();
    assert_eq!(denied.code, "boat_lease_denied");
}

#[test]
fn ensure_endpoint_uses_patch_extend_only_waits_ready_and_surfaces_renewal_error() {
    let host = FakeHost::default();
    *host.acp_state_sequence.lock().unwrap() = vec![
        "provisioning".to_owned(),
        "starting".to_owned(),
        "ready".to_owned(),
    ];
    host.kv.lock().unwrap().insert(
        (
            crate::manifest::NAMESPACE.to_owned(),
            crate::manifest::CONFIG_KEY.to_owned(),
        ),
        json!({
            "api_key": "boat_test_key",
            "ready_poll_interval_ms": 1,
            "ready_timeout_ms": 1000
        }),
    );
    let _ = block_on(api::dispatch(
        &host,
        SERVICE,
        "ensure_endpoint",
        encode(&EnsureAcpEndpointReq {
            session_id: "s-ready".to_owned(),
            idle_timeout_secs: 60,
            force_refresh: false,
        })
        .unwrap(),
    ))
    .unwrap();
    let log = host.http_log.lock().unwrap().clone();
    assert!(log.iter().all(|(_, u, _)| !u.ends_with("/extend")));
    let create_body = log
        .iter()
        .find(|(m, u, _)| m == "POST" && u.ends_with("/sandboxes"))
        .and_then(|(_, _, b)| b.as_ref())
        .unwrap();
    assert_eq!(create_body["ttlSeconds"], json!(900));
    let patch_body = log
        .iter()
        .find(|(m, u, _)| m == "PATCH" && u.ends_with("/sandboxes/bx_acp_1"))
        .and_then(|(_, _, b)| b.as_ref())
        .unwrap();
    assert_eq!(patch_body["ttlSeconds"], json!(900));
    assert_eq!(patch_body["extendOnly"], json!(true));

    *host.fail_patch_status.lock().unwrap() = Some(500);
    let err = block_on(api::dispatch(
        &host,
        SERVICE,
        "ensure_endpoint",
        encode(&EnsureAcpEndpointReq {
            session_id: "s-fail".to_owned(),
            idle_timeout_secs: 60,
            force_refresh: true,
        })
        .unwrap(),
    ))
    .unwrap_err();
    assert_eq!(err.code, "boat_http");
}

#[test]
fn passive_peek_never_renews_or_wakes_and_returns_null_when_archived() {
    let host = FakeHost::default();
    host.kv.lock().unwrap().insert(
        (
            crate::manifest::NAMESPACE.to_owned(),
            crate::manifest::CONFIG_KEY.to_owned(),
        ),
        json!({"proxy_token":"test-token"}),
    );
    block_on(api::mount(&host)).unwrap();
    host.kv.lock().unwrap().insert(
        (
            crate::manifest::NAMESPACE.to_owned(),
            crate::manifest::STATE_KEY.to_owned(),
        ),
        json!({
            "sandbox_id": "bx_acp_1",
            "endpoint_url": "https://bx-acp-1-7430.on.boat.dev",
            "identity": identity(),
            "verified_at_ms": 1
        }),
    );
    host.seed_owned("bx_acp_1");
    *host.acp_state_sequence.lock().unwrap() = vec!["ready".to_owned(), "archived".to_owned()];

    let awake = block_on(api::dispatch(&host, SERVICE, "peek_endpoint", Value::Null)).unwrap();
    assert!(!awake.is_null());

    let asleep = block_on(api::dispatch(&host, SERVICE, "peek_endpoint", Value::Null)).unwrap();
    assert!(asleep.is_null());

    let log = host.http_log.lock().unwrap().clone();
    assert!(log.iter().all(|(m, _, _)| m == "GET"));
    assert_eq!(*host.resumed.lock().unwrap(), 0);
    assert_eq!(*host.created_count.lock().unwrap(), 0);
}

#[test]
fn warm_wake_preserves_endpoint_uses_direct_resume_and_skips_get_commands_and_host() {
    let host = FakeHost::default();
    block_on(api::mount(&host)).unwrap();
    let req = encode(&EnsureAcpEndpointReq {
        session_id: "s-warm".to_owned(),
        idle_timeout_secs: 600,
        force_refresh: false,
    })
    .unwrap();
    let first: AcpHostEndpoint =
        serde_json::from_value(block_on(api::dispatch(&host, SERVICE, "ensure_endpoint", req.clone())).unwrap())
            .unwrap();
    let _ = block_on(api::dispatch(&host, SERVICE, "sleep", Value::Null)).unwrap();
    let saved = host
        .kv
        .lock()
        .unwrap()
        .get(&(
            crate::manifest::NAMESPACE.to_owned(),
            crate::manifest::STATE_KEY.to_owned(),
        ))
        .cloned()
        .unwrap();
    assert_eq!(saved["endpoint_url"], json!(first.endpoint_url));
    assert_eq!(saved["identity"], identity());
    assert_eq!(saved["verified_at_ms"], json!(0));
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
    host.vm_commands.lock().unwrap().clear();
    *host.health_calls.lock().unwrap() = 0;

    let woke: AcpHostEndpoint =
        serde_json::from_value(block_on(api::dispatch(&host, SERVICE, "ensure_endpoint", req)).unwrap())
            .unwrap();
    assert_eq!(woke.endpoint_url, first.endpoint_url);
    assert_eq!(woke.headers, first.headers);
    let log = host.http_log.lock().unwrap().clone();
    let gets = log
        .iter()
        .filter(|(m, u, _)| m == "GET" && u.ends_with("/sandboxes/bx_acp_1"))
        .count();
    assert_eq!(gets, 0);
    assert_eq!(log.iter().filter(|(_, u, _)| u.ends_with("/resume")).count(), 1);
    assert_eq!(log.iter().filter(|(_, u, _)| u.ends_with("/commands")).count(), 0);
    assert_eq!(log.iter().filter(|(_, u, _)| u.ends_with("/host")).count(), 0);
    assert_eq!(log.iter().filter(|(_, u, _)| u.ends_with("/manifest.json")).count(), 0);
    assert_eq!(*host.health_calls.lock().unwrap(), 1);
    assert!(host.vm_commands.lock().unwrap().is_empty());
}

#[test]
fn mid_stop_archiving_waits_then_resumes_cleanly_on_warm_wake() {
    let host = FakeHost::default();
    host.kv.lock().unwrap().insert(
        (
            crate::manifest::NAMESPACE.to_owned(),
            crate::manifest::CONFIG_KEY.to_owned(),
        ),
        json!({ "api_key": "boat_shared_key", "ready_poll_interval_ms": 1, "ready_timeout_ms": 1000 }),
    );
    let req = encode(&EnsureAcpEndpointReq {
        session_id: "s-arch".to_owned(),
        idle_timeout_secs: 600,
        force_refresh: false,
    })
    .unwrap();
    let first: AcpHostEndpoint =
        serde_json::from_value(block_on(api::dispatch(&host, SERVICE, "ensure_endpoint", req.clone())).unwrap())
            .unwrap();
    let _ = block_on(api::dispatch(&host, SERVICE, "sleep", Value::Null)).unwrap();
    *host.acp_state_sequence.lock().unwrap() = vec![
        "archiving".to_owned(),
        "stopping".to_owned(),
        "archived".to_owned(),
    ];
    *host.resume_sandbox_body.lock().unwrap() = Some(json!({
        "ok": true,
        "sandbox": {
            "id": "bx_acp_1",
            "state": "ready",
            "archiveAfter": "2099-01-01T00:00:00Z"
        }
    }));
    host.http_log.lock().unwrap().clear();
    let woke: AcpHostEndpoint =
        serde_json::from_value(block_on(api::dispatch(&host, SERVICE, "ensure_endpoint", req)).unwrap())
            .unwrap();
    assert_eq!(woke.endpoint_url, first.endpoint_url);
    let log = host.http_log.lock().unwrap().clone();
    assert_eq!(log.iter().filter(|(_, u, _)| u.ends_with("/resume")).count(), 1);
    assert_eq!(log.iter().filter(|(_, u, _)| u.ends_with("/commands")).count(), 0);
    assert_eq!(log.iter().filter(|(_, u, _)| u.ends_with("/host")).count(), 0);
}

#[test]
fn warm_wake_falls_back_when_expected_sha_is_configured() {
    let host = FakeHost::default();
    block_on(api::mount(&host)).unwrap();
    let req = encode(&EnsureAcpEndpointReq {
        session_id: "s-sha".to_owned(),
        idle_timeout_secs: 600,
        force_refresh: false,
    })
    .unwrap();
    let _ = block_on(api::dispatch(&host, SERVICE, "ensure_endpoint", req.clone())).unwrap();
    let _ = block_on(api::dispatch(&host, SERVICE, "sleep", Value::Null)).unwrap();
    host.kv.lock().unwrap().insert(
        (
            crate::manifest::NAMESPACE.to_owned(),
            crate::manifest::CONFIG_KEY.to_owned(),
        ),
        json!({ "proxy_binary_sha256": "a".repeat(64) }),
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
    let _ = block_on(api::dispatch(&host, SERVICE, "ensure_endpoint", req)).unwrap();
    let log = host.http_log.lock().unwrap().clone();
    assert_eq!(log.iter().filter(|(_, u, _)| u.ends_with("/commands")).count(), 1);
    assert_eq!(log.iter().filter(|(_, u, _)| u.ends_with("/host")).count(), 0);
    assert!(*host.health_calls.lock().unwrap() >= 1);
}

#[cfg(all(feature = "native", target_os = "linux"))]
#[test]
fn deployment_rejects_corrupt_missing_or_unrunnable_assets() {
    let result = std::process::Command::new("python3")
        .args(["-I", "tests/deployment.py", "ReleaseTests"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("DEPLOY_COMMAND", crate::provision::DEPLOY_COMMAND)
        .status()
        .unwrap();
    assert!(result.success());
}

#[test]
fn cloud_peek_never_requests_a_direct_proxy_endpoint() {
    let host = FakeHost::default();
    host.kv
        .lock()
        .unwrap()
        .insert(("runtimes".into(), "default".into()), json!("remote"));
    let result = block_on(api::dispatch(&host, SERVICE, "peek_endpoint", Value::Null));
    assert_eq!(result, Ok(Value::Null));
    assert!(host.http_log.lock().unwrap().is_empty());
}

fn ensure_endpoint_req(session_id: &str, idle_timeout_secs: u64, force_refresh: bool) -> Value {
    encode(&EnsureAcpEndpointReq {
        session_id: session_id.to_owned(),
        idle_timeout_secs,
        force_refresh,
    })
    .unwrap()
}

fn patch_vm_state(host: &FakeHost, field: &str, value: Value) {
    let key = (
        crate::manifest::NAMESPACE.to_owned(),
        crate::manifest::STATE_KEY.to_owned(),
    );
    host.kv.lock().unwrap().get_mut(&key).unwrap()[field] = value;
}

#[test]
fn hot_endpoint_trust_window_skips_boat_and_health_and_respects_bypasses() {
    let host = FakeHost::default();
    block_on(api::mount(&host)).unwrap();
    let call_ensure = |force_refresh: bool| -> AcpHostEndpoint {
        serde_json::from_value(
            block_on(api::dispatch(
                &host,
                SERVICE,
                "ensure_endpoint",
                ensure_endpoint_req("s-hot", 60, force_refresh),
            ))
            .unwrap(),
        )
        .unwrap()
    };
    let first = call_ensure(false);
    host.http_log.lock().unwrap().clear();
    *host.health_calls.lock().unwrap() = 0;

    assert_eq!(call_ensure(false).endpoint_url, first.endpoint_url);
    assert!(host.http_log.lock().unwrap().is_empty());
    assert_eq!(*host.health_calls.lock().unwrap(), 0);

    let peeked: AcpHostEndpoint = serde_json::from_value(
        block_on(api::dispatch(&host, SERVICE, "peek_endpoint", Value::Null)).unwrap(),
    )
    .unwrap();
    assert_eq!(peeked.endpoint_url, first.endpoint_url);
    assert!(host.http_log.lock().unwrap().is_empty());
    assert_eq!(*host.health_calls.lock().unwrap(), 0);

    let now = crate::lease::now_epoch_ms();
    for (field, val, force) in [
        ("archive_after_ms", json!(now.saturating_add(90_000)), false),
        ("verified_at_ms", json!(now.saturating_sub(30_000)), false),
        ("verified_at_ms", json!(now), true),
    ] {
        host.http_log.lock().unwrap().clear();
        *host.health_calls.lock().unwrap() = 0;
        patch_vm_state(&host, field, val);
        assert_eq!(call_ensure(force).endpoint_url, first.endpoint_url);
        assert!(!host.http_log.lock().unwrap().is_empty());
        assert!(*host.health_calls.lock().unwrap() >= 1);
    }
}

#[test]
fn proxy_idle_secs_is_aligned_to_at_least_360_in_deploy_payload_and_script() {
    let host = FakeHost::default();
    block_on(api::mount(&host)).unwrap();
    let _ = block_on(api::dispatch(
        &host,
        SERVICE,
        "ensure_endpoint",
        encode(&EnsureAcpEndpointReq {
            session_id: "s-idle".to_owned(),
            idle_timeout_secs: 60,
            force_refresh: false,
        })
        .unwrap(),
    ))
    .unwrap();
    let log = host.http_log.lock().unwrap();
    let (_, _, Some(cmd_body)) = log
        .iter()
        .find(|(m, u, _)| m == "POST" && u.ends_with("/commands"))
        .unwrap()
    else {
        panic!("missing deploy command");
    };
    let deploy_spec: Value =
        serde_json::from_str(cmd_body["env"]["NACHO_ACP_DEPLOY"].as_str().unwrap()).unwrap();
    assert!(
        deploy_spec["idle"].as_u64().unwrap() >= api::MIN_PROXY_IDLE_SECS,
        "expected idle >= 360, got {}",
        deploy_spec["idle"]
    );
    assert_eq!(deploy_spec["idle"], json!(900));
    assert_eq!(api::proxy_idle_secs(600, 600), 600);
    assert!(crate::provision::DEPLOY_COMMAND.contains("max(int(spec[\"idle\"]), 360)"));
}

struct BarrierPeekHost {
    inner: FakeHost,
    health_started: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

struct WaitFlag(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl std::future::Future for WaitFlag {
    type Output = ();
    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        if self.0.load(std::sync::atomic::Ordering::SeqCst) {
            std::task::Poll::Ready(())
        } else {
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    }
}

impl Host for BarrierPeekHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        if service == services::HTTP && method == "request" {
            let url = input["url"].as_str().unwrap_or_default().to_owned();
            if url.ends_with("/health") {
                self.health_started
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                return self.inner.call(service, method, input);
            }
            if url.contains("/sandboxes/bx_acp_1") {
                let flag = self.health_started.clone();
                return Box::pin(async move {
                    WaitFlag(flag).await;
                    self.inner.call(service, method, input).await
                });
            }
        }
        self.inner.call(service, method, input)
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.inner.emit(topic, data)
    }
}

#[test]
fn peek_endpoint_runs_sandbox_get_and_health_probe_concurrently_outside_hot_window() {
    let host = BarrierPeekHost {
        inner: FakeHost::default(),
        health_started: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    host.inner.kv.lock().unwrap().insert(
        (
            crate::manifest::NAMESPACE.to_owned(),
            crate::manifest::CONFIG_KEY.to_owned(),
        ),
        json!({"proxy_token": "test-token"}),
    );
    host.inner.kv.lock().unwrap().insert(
        (
            crate::manifest::NAMESPACE.to_owned(),
            crate::manifest::STATE_KEY.to_owned(),
        ),
        json!({
            "sandbox_id": "bx_acp_1",
            "endpoint_url": "https://bx-acp-1-7430.on.boat.dev",
            "identity": identity(),
            "verified_at_ms": 1
        }),
    );
    host.inner.seed_owned("bx_acp_1");

    let ep: AcpHostEndpoint = serde_json::from_value(
        block_on(api::dispatch(&host, SERVICE, "peek_endpoint", Value::Null)).unwrap(),
    )
    .unwrap();
    assert_eq!(ep.endpoint_url, "https://bx-acp-1-7430.on.boat.dev");
    assert!(host.health_started.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn reset_vm_advances_generation_and_clears_cached_binding() {
    let host = FakeHost::default();
    block_on(api::mount(&host)).unwrap();
    let key = (
        crate::manifest::NAMESPACE.to_owned(),
        crate::manifest::STATE_KEY.to_owned(),
    );
    host.kv.lock().unwrap().insert(
        key.clone(),
        json!({
            "sandbox_id": "bx_old_legacy",
            "endpoint_url": "https://old.on.boat.dev",
            "restored_generation": 2
        }),
    );
    let res: nacho_contracts::ui::UiActionRes = serde_json::from_value(
        block_on(api::dispatch(&host, SERVICE, "reset_vm", Value::Null)).unwrap(),
    )
    .unwrap();
    assert!(res.ok);
    assert_eq!(res.data["generation"], json!(3));
    let stored = host.kv.lock().unwrap().get(&key).cloned().unwrap();
    assert_eq!(stored["sandbox_id"], json!(""));
    assert_eq!(stored["restored_generation"], json!(3));
    assert!(host.http_log.lock().unwrap().is_empty());
}

#[cfg(feature = "native")]
#[path = "../../boat-client/tests/support/cloud.rs"]
mod device;

#[cfg(feature = "native")]
mod cloud;
