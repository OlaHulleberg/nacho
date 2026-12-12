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
use crate::manifest::{BOAT_SANDBOX_SERVICE, SERVICE};

#[derive(Default)]
struct FakeHost {
    kv: Mutex<BTreeMap<(String, String), Value>>,
    registered: Mutex<Vec<RegisterAcpHostReq>>,
    stopped: Mutex<bool>,
    resumed: Mutex<usize>,
    listed_sandboxes: Mutex<Vec<Value>>,
    created_count: Mutex<usize>,
    fail_first_cmd_504: Mutex<bool>,
    fail_health_probe: Mutex<bool>,
    last_health_timeout_ms: Mutex<Option<u64>>,
    last_boat_timeout_ms: Mutex<Option<u64>>,
    vm_commands: Mutex<Vec<String>>,
    vm_cmd_responses: Mutex<Vec<Value>>,
    resumed_ids: Mutex<Vec<String>>,
    http_log: Mutex<Vec<(String, String, Option<Value>)>>,
    acp_state_sequence: Mutex<Vec<String>>,
    fail_patch_status: Mutex<Option<u16>>,
    patch_archive_after: Mutex<Option<String>>,
}

impl FakeHost {
    fn handle_health_probe(&self, req: &HttpRequest) -> Result<Value, HostError> {
        *self.last_health_timeout_ms.lock().unwrap() = req.timeout_ms;
        if *self.fail_health_probe.lock().unwrap() {
            return Err(HostError::new("http", "operation timed out"));
        }
        encode(&HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: json!({ "ok": true, "proxy_api": crate::provision::MIN_PROXY_API }).to_string(),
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
        json!({ "ok": true, "exitCode": 0, "stdout": "READY\n", "stderr": "" })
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
        let body = self.route_boat_request(&req);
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
        self.resumed_ids.lock().unwrap().iter().any(|item| item == id)
    }

    fn route_sandbox_get(&self, url: &str) -> Value {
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

    fn route_sandbox_patch(&self) -> Value {
        let mut sandbox = json!({ "id": "bx_acp_1", "state": "ready" });
        if let Some(ts) = self.patch_archive_after.lock().unwrap().clone()
            && let Some(obj) = sandbox.as_object_mut()
        {
            obj.insert("archiveAfter".to_owned(), Value::String(ts));
        }
        json!({ "ok": true, "sandbox": sandbox })
    }

    fn route_boat_request(&self, req: &HttpRequest) -> Value {
        if req.method == "GET" {
            return self.route_sandbox_get(&req.url);
        }
        if req.method == "PATCH" && req.url.contains("/sandboxes/") {
            return self.route_sandbox_patch();
        }
        if req.method == "POST" && req.url.ends_with("/sandboxes") {
            let payload: Value = serde_json::from_str(req.body.as_deref().unwrap_or("{}")).unwrap();
            assert_eq!(payload["name"], json!("Nacho ACP Proxy"));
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
            if let Some(id) = req.url.strip_suffix("/resume").and_then(|u| u.rsplit('/').next()) {
                self.resumed_ids.lock().unwrap().push(id.to_owned());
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
            (services::STORAGE, "kv_get") => {
                let req: KvGetReq = serde_json::from_value(input).unwrap();
                let value = self
                    .kv
                    .lock()
                    .unwrap()
                    .get(&(req.namespace, req.key))
                    .cloned();
                encode(&KvGetRes { value })
            }
            (services::STORAGE, "kv_put") => {
                let req: KvPutReq = serde_json::from_value(input).unwrap();
                self.kv
                    .lock()
                    .unwrap()
                    .insert((req.namespace, req.key), req.value);
                Ok(Value::Null)
            }
            (BOAT_SANDBOX_SERVICE, "export_config") => {
                Ok(json!({ "api_key": "boat_shared_key" }))
            }
            (services::ACP_REMOTE, "register_host") => {
                let req: RegisterAcpHostReq = serde_json::from_value(input).unwrap();
                self.registered.lock().unwrap().push(req);
                Ok(Value::Null)
            }
            (services::HTTP, "request") => self.handle_http(input),
            _ => Err(HostError::new("unknown_method", format!("{service}.{method}"))),
        };
        Box::pin(async move { out })
    }

    fn emit<'a>(&'a self, _topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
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

    let script = crate::provision::build_install_script(&spec);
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
    assert!(script.contains("flock 9"));
    assert!(script.contains("sha256sum"));
    assert!(script.contains(".candidate"));
    assert!(script.contains("--version"));
    assert!(script.contains("mv -f \"$CANDIDATE\" \"$DEST\""));
    assert_eq!(
        crate::provision::parse_probe(""),
        crate::provision::ProxyProbe::Missing
    );
    assert_eq!(
        crate::provision::parse_probe("READY\n"),
        crate::provision::ProxyProbe::Ready
    );
    assert_eq!(
        crate::provision::parse_probe("OUTDATED\n"),
        crate::provision::ProxyProbe::Outdated
    );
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
    let err = api::format_boat_http_error(
        504,
        r#"{"ok":false,"status":504,"code":"sandbox_unresponsive","message":"Sandbox did not answer."}"#,
    );
    assert_eq!(err.code, "boat_sandbox_unresponsive");
    assert_eq!(err.message, "Boat.dev (504): Sandbox did not answer.");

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
    *host.vm_cmd_responses.lock().unwrap() = vec![
        json!({ "ok": true, "exitCode": 0, "stdout": "OUTDATED\n", "stderr": "" }),
        json!({
            "ok": true,
            "exitCode": 1,
            "stdout": "",
            "stderr": "error: SHA-256 mismatch for nacho-acp-proxy-linux-x86_64\n"
        }),
    ];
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
fn export_import_syncs_sandbox_id_and_adopts_existing_proxy_vm() {
    let source = FakeHost::default();
    block_on(api::mount(&source)).unwrap();
    let _ = block_on(api::dispatch(
        &source,
        SERVICE,
        "ensure_endpoint",
        encode(&EnsureAcpEndpointReq {
            session_id: "s1".to_owned(),
            idle_timeout_secs: 300,
            force_refresh: false,
        })
        .unwrap(),
    ))
    .unwrap();
    let exported = block_on(api::dispatch(&source, SERVICE, "export_config", Value::Null)).unwrap();
    assert_eq!(exported["sandbox_id"], json!("bx_acp_1"));
    assert!(exported.get("proxy_source_ref").is_none());

    let remote = FakeHost::default();
    let _ = block_on(api::dispatch(&remote, SERVICE, "import_config", exported)).unwrap();
    let _ = block_on(api::dispatch(
        &remote,
        SERVICE,
        "ensure_endpoint",
        encode(&EnsureAcpEndpointReq {
            session_id: "s2".to_owned(),
            idle_timeout_secs: 300,
            force_refresh: false,
        })
        .unwrap(),
    ))
    .unwrap();
    assert_eq!(*remote.created_count.lock().unwrap(), 0);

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
    assert_eq!(*fresh.created_count.lock().unwrap(), 0);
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
            "verified_at_ms": 1
        }),
    );
    host.listed_sandboxes.lock().unwrap().push(json!({
        "id": "bx_archived_1",
        "name": "Nacho ACP Proxy",
        "state": "archived"
    }));
    *host.fail_health_probe.lock().unwrap() = true;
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
fn force_refresh_restarts_proxy_and_skips_synthetic_loop_status() {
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
    assert!(cmds.iter().any(|c| c.contains("pkill -x nacho-acp-proxy")));
    assert!(
        cmds.iter()
            .any(|c| c.contains("Authorization: Bearer $NACHO_ACP_TOKEN"))
    );
}

#[test]
fn iso_timestamp_and_shorter_grant_renewal_schedule() {
    use crate::lease::{
        LeaseGrant, LeasePolicy, next_renewal_delay_ms, parse_iso_epoch_ms, verify_lease_response,
    };

    assert_eq!(parse_iso_epoch_ms("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(parse_iso_epoch_ms("1970-01-01T00:01:00.25Z"), Some(60_250));
    assert_eq!(
        parse_iso_epoch_ms("1970-01-01T02:00:00+02:00"),
        Some(0)
    );
    assert_eq!(parse_iso_epoch_ms("not-a-timestamp"), None);

    let cfg = api::BoatAcpConfig::default();
    let policy = LeasePolicy::from_config(&cfg);
    assert_eq!(policy.active_ttl_secs(60), 300);
    assert_eq!(policy.renew_interval_ms, 60_000);
    assert_eq!(policy.ready_poll_interval_ms, 1_000);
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
    assert_eq!(create_body["ttlSeconds"], json!(300));
    let patch_body = log
        .iter()
        .find(|(m, u, _)| m == "PATCH" && u.ends_with("/sandboxes/bx_acp_1"))
        .and_then(|(_, _, b)| b.as_ref())
        .unwrap();
    assert_eq!(patch_body["ttlSeconds"], json!(300));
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
    assert_eq!(err.code, "boat_acp_http");
}

#[test]
fn passive_peek_never_renews_or_wakes_and_returns_null_when_archived() {
    let host = FakeHost::default();
    block_on(api::mount(&host)).unwrap();
    host.kv.lock().unwrap().insert(
        (
            crate::manifest::NAMESPACE.to_owned(),
            crate::manifest::STATE_KEY.to_owned(),
        ),
        json!({
            "sandbox_id": "bx_acp_1",
            "endpoint_url": "https://bx-acp-1-7430.on.boat.dev",
            "verified_at_ms": 1
        }),
    );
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

#[cfg(all(feature = "native", unix))]
mod script_execution_tests {
    use std::collections::BTreeMap;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::api::BoatAcpConfig;
    use crate::provision::{build_install_script, resolve_install_spec};

    struct LocalHttpServer {
        base_url: String,
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl LocalHttpServer {
        fn start(routes: BTreeMap<String, (u16, Vec<u8>)>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let addr = listener.local_addr().unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_flag = Arc::clone(&stop);
            let handle = std::thread::spawn(move || {
                while !stop_flag.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => serve_once(&mut stream, &routes),
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(std::time::Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                base_url: format!("http://{addr}"),
                stop,
                handle: Some(handle),
            }
        }
    }

    impl Drop for LocalHttpServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn serve_once(stream: &mut std::net::TcpStream, routes: &BTreeMap<String, (u16, Vec<u8>)>) {
        let _ = stream.set_nonblocking(false);
        let mut buf = [0_u8; 4096];
        let n = stream.read(&mut buf).unwrap_or(0);
        let req_line = String::from_utf8_lossy(&buf[..n]);
        let path = req_line
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or("/");
        let (status, body) = routes
            .get(path)
            .cloned()
            .unwrap_or_else(|| (404, b"not found".to_vec()));
        let reason = if status == 200 { "OK" } else { "Not Found" };
        let header = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(header.as_bytes());
        let _ = stream.write_all(&body);
    }

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "nacho-boat-install-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sha256_of(path: &Path) -> String {
        let out = Command::new("sha256sum").arg(path).output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .to_owned()
    }

    fn run_script(dir: &Path, dest: &Path, script: &str) -> std::process::Output {
        Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .current_dir(dir)
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", dir)
            .env("NACHO_ACP_INSTALL_DEST", dest)
            .env("NACHO_ACP_INSTALL_LOG", dir.join("install.log"))
            .env("NACHO_ACP_INSTALL_LOCK", dir.join("install.lock"))
            .output()
            .unwrap()
    }

    fn host_arch() -> String {
        let out = Command::new("uname").arg("-m").output().unwrap();
        match String::from_utf8(out.stdout).unwrap().trim() {
            "x86_64" | "amd64" => "x86_64".to_owned(),
            "aarch64" | "arm64" => "aarch64".to_owned(),
            other => other.to_owned(),
        }
    }

    fn seed_old_binary(dir: &Path) -> (PathBuf, Vec<u8>) {
        let dest = dir.join("bin/nacho-acp-proxy");
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        let old_bytes = b"#!/bin/sh\necho old-api-14\n".to_vec();
        std::fs::write(&dest, &old_bytes).unwrap();
        (dest, old_bytes)
    }

    fn run_against_server(dir: &Path, dest: &Path, base_url: &str) -> std::process::Output {
        let cfg = BoatAcpConfig {
            proxy_binary_url: Some(format!("{base_url}/nacho-acp-proxy-linux-{{arch}}")),
            ..BoatAcpConfig::default()
        };
        let script = build_install_script(&resolve_install_spec(&cfg).unwrap());
        run_script(dir, dest, &script)
    }

    #[test]
    fn shell_installer_rejects_corrupt_and_missing_assets() {
        let dir = temp_dir("failures");
        let (dest, old_bytes) = seed_old_binary(&dir);
        let asset = format!("nacho-acp-proxy-linux-{}", host_arch());
        let expected_sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let sums = format!("{expected_sha}  {asset}\n").into_bytes();

        let mut corrupt_routes = BTreeMap::new();
        corrupt_routes.insert(format!("/{asset}"), (200, b"corrupted-payload".to_vec()));
        corrupt_routes.insert("/SHA256SUMS".to_owned(), (200, sums));
        let corrupt_srv = LocalHttpServer::start(corrupt_routes);
        let corrupt_out = run_against_server(&dir, &dest, &corrupt_srv.base_url);
        assert!(!corrupt_out.status.success());
        assert_eq!(std::fs::read(&dest).unwrap(), old_bytes);
        assert!(!dir.join("bin/nacho-acp-proxy.candidate").exists());

        let missing_srv = LocalHttpServer::start(BTreeMap::new());
        let missing_out = run_against_server(&dir, &dest, &missing_srv.base_url);
        assert!(!missing_out.status.success());
        assert_eq!(std::fs::read(&dest).unwrap(), old_bytes);
        assert!(!dir.join("bin/nacho-acp-proxy.candidate").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_installer_upgrades_with_verified_sha256() {
        let dir = temp_dir("upgrade");
        let (dest, _) = seed_old_binary(&dir);
        let good_bytes = b"#!/bin/sh\necho 'nacho-acp-proxy 0.1.0 (proxy_api=15)'\n".to_vec();
        let good_src = dir.join("good-src");
        std::fs::write(&good_src, &good_bytes).unwrap();
        let good_sha = sha256_of(&good_src);
        let asset = format!("nacho-acp-proxy-linux-{}", host_arch());

        let mut routes = BTreeMap::new();
        routes.insert(format!("/{asset}"), (200, good_bytes.clone()));
        routes.insert(
            "/SHA256SUMS".to_owned(),
            (200, format!("{good_sha}  {asset}\n").into_bytes()),
        );
        let srv = LocalHttpServer::start(routes);
        let out = run_against_server(&dir, &dest, &srv.base_url);
        assert!(
            out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(std::fs::read(&dest).unwrap(), good_bytes);
        assert!(!dir.join("bin/nacho-acp-proxy.candidate").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_installer_rejects_unrunnable_candidate_even_with_valid_sha256() {
        let dir = temp_dir("smoke");
        let dest = dir.join("bin/nacho-acp-proxy");
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        let old_bytes = b"#!/bin/sh\necho old-api-14\n".to_vec();
        std::fs::write(&dest, &old_bytes).unwrap();

        let bad_bin = b"not-a-valid-elf-or-script".to_vec();
        let bad_src = dir.join("bad-src");
        std::fs::write(&bad_src, &bad_bin).unwrap();
        let bad_sha = sha256_of(&bad_src);

        let arch = host_arch();
        let asset = format!("nacho-acp-proxy-linux-{arch}");
        let mut routes = BTreeMap::new();
        routes.insert(format!("/{asset}"), (200, bad_bin));
        let srv = LocalHttpServer::start(routes);
        let cfg = BoatAcpConfig {
            proxy_binary_url: Some(format!("{}/nacho-acp-proxy-linux-{{arch}}", srv.base_url)),
            proxy_binary_sha256: Some(bad_sha),
            ..BoatAcpConfig::default()
        };
        let out = run_script(
            &dir,
            &dest,
            &build_install_script(&resolve_install_spec(&cfg).unwrap()),
        );
        assert!(!out.status.success());
        assert_eq!(std::fs::read(&dest).unwrap(), old_bytes);
        assert!(!dir.join("bin/nacho-acp-proxy.candidate").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn verify_path_has_no_rust_toolchain(dir: &Path) {
        let out = Command::new("/bin/sh")
            .arg("-c")
            .arg("command -v cargo || command -v rustc || command -v rustup || true")
            .current_dir(dir)
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&out.stdout).trim().is_empty(),
            "stripped PATH unexpectedly contained Rust toolchain"
        );
    }

    fn poll_loopback_health(port: u16, token: &str) -> serde_json::Value {
        let url = format!("http://127.0.0.1:{port}/health");
        for _ in 0..40 {
            let out = Command::new("curl")
                .args(["-sf", "-H", &format!("Authorization: Bearer {token}"), &url])
                .output()
                .unwrap();
            if out.status.success()
                && let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout)
            {
                return val;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("nacho-acp-proxy did not answer /health on port {port}");
    }

    #[test]
    #[ignore]
    fn e2e_real_compiled_proxy_upgrade_and_health() {
        let bin_path = PathBuf::from(std::env::var("NACHO_E2E_PROXY_BIN").unwrap());
        let compiled_bytes = std::fs::read(&bin_path).unwrap();
        let compiled_sha = sha256_of(&bin_path);
        let dir = temp_dir("real-e2e");
        let workdir = dir.join("empty-workdir");
        std::fs::create_dir_all(&workdir).unwrap();
        verify_path_has_no_rust_toolchain(&workdir);

        let (dest, old_bytes) = seed_old_binary(&dir);
        let asset = format!("nacho-acp-proxy-linux-{}", host_arch());
        let sums = format!("{compiled_sha}  {asset}\n").into_bytes();

        let mut corrupt = BTreeMap::new();
        corrupt.insert(format!("/{asset}"), (200, b"corrupt-binary-bytes".to_vec()));
        corrupt.insert("/SHA256SUMS".to_owned(), (200, sums.clone()));
        let corrupt_srv = LocalHttpServer::start(corrupt);
        assert!(!run_against_server(&dir, &dest, &corrupt_srv.base_url).status.success());
        assert_eq!(std::fs::read(&dest).unwrap(), old_bytes);

        let missing_srv = LocalHttpServer::start(BTreeMap::new());
        assert!(!run_against_server(&dir, &dest, &missing_srv.base_url).status.success());
        assert_eq!(std::fs::read(&dest).unwrap(), old_bytes);

        let mut valid = BTreeMap::new();
        valid.insert(format!("/{asset}"), (200, compiled_bytes));
        valid.insert("/SHA256SUMS".to_owned(), (200, sums));
        let valid_srv = LocalHttpServer::start(valid);
        let up = run_against_server(&dir, &dest, &valid_srv.base_url);
        assert!(up.status.success(), "{}", String::from_utf8_lossy(&up.stderr));
        assert_eq!(sha256_of(&dest), compiled_sha);

        let probe_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe_listener.local_addr().unwrap().port();
        drop(probe_listener);
        let token = "e2e-verified-token";
        let mut child = Command::new(&dest)
            .args(["--bind", "127.0.0.1", "--port", &port.to_string(), "--token", token])
            .current_dir(&workdir)
            .env("PATH", "/usr/bin:/bin")
            .spawn()
            .unwrap();
        let health = poll_loopback_health(port, token);
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(health["proxy_api"], serde_json::json!(15));
        assert_eq!(health["ok"], serde_json::json!(true));
        assert!(health["version"].as_str().is_some());
    }
}
