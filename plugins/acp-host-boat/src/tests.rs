#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::acp_remote::RegisterAcpHostReq;
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture, block_on, encode};
use crate::manifest::SERVICE;

#[path = "../../boat-client/tests/support/mod.rs"]
mod support;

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
    health_responses: Mutex<Vec<Result<HttpResponse, HostError>>>,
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

impl FakeHost {
    fn handle_health_probe(&self, req: &HttpRequest) -> Result<Value, HostError> {
        *self.health_calls.lock().unwrap() += 1;
        *self.last_health_timeout_ms.lock().unwrap() = req.timeout_ms;
        assert!(req.headers["authorization"].starts_with("Bearer "));
        if let Some(next) = {
            let mut queue = self.health_responses.lock().unwrap();
            if queue.is_empty() {
                None
            } else {
                Some(queue.remove(0))
            }
        } {
            return match next {
                Ok(resp) => encode(&resp),
                Err(err) => Err(err),
            };
        }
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
        let err = ensure(false).unwrap_err();
        assert_eq!(err.code, "boat_acp_route");
        assert!(err.message.contains("did not match authenticated loopback health"));
        *host.health_override.lock().unwrap() = Some(json!({"ok":true, "proxy_api":17}));
        let unauth = ensure(false).unwrap_err();
        assert_eq!(unauth.code, "boat_acp_route");
        assert!(unauth.message.contains("unauthenticated health"));
        assert_eq!(ensure(true).unwrap_err().code, "boat_acp_route");
    }
}

fn configure_fast_route_policy(host: &FakeHost, ready_timeout_ms: u64) {
    let key = (
        crate::manifest::NAMESPACE.to_owned(),
        crate::manifest::CONFIG_KEY.to_owned(),
    );
    host.kv.lock().unwrap().insert(
        key,
        json!({
            "api_key": "boat_test_key",
            "ready_poll_interval_ms": 5,
            "ready_timeout_ms": ready_timeout_ms,
        }),
    );
}

#[test]
fn hosted_route_verification_retries_transient_propagation_and_recovers() {
    let host = FakeHost::default();
    configure_fast_route_policy(&host, 500);
    block_on(api::mount(&host)).unwrap();
    *host.health_responses.lock().unwrap() = vec![
        Ok(HttpResponse {
            status: 404,
            headers: BTreeMap::new(),
            body: "not found".to_owned(),
        }),
        Ok(HttpResponse {
            status: 502,
            headers: BTreeMap::new(),
            body: "bad gateway".to_owned(),
        }),
        Err(HostError::new("http", "connection reset")),
    ];
    let endpoint = block_on(api::dispatch(
        &host,
        SERVICE,
        "ensure_endpoint",
        json!({"session_id":"s1","idle_timeout_secs":60,"force_refresh":false}),
    ))
    .unwrap();
    assert_eq!(
        endpoint["endpoint_url"].as_str(),
        Some("https://bx-acp-1-7430.on.boat.dev")
    );
    assert_eq!(*host.health_calls.lock().unwrap(), 4);
}

#[test]
fn hosted_route_verification_reports_status_and_reexposes_when_route_stays_unavailable() {
    let host = FakeHost::default();
    configure_fast_route_policy(&host, 60);
    block_on(api::mount(&host)).unwrap();
    *host.health_responses.lock().unwrap() = (0..32)
        .map(|_| {
            Ok(HttpResponse {
                status: 404,
                headers: BTreeMap::new(),
                body: "not found".to_owned(),
            })
        })
        .collect();
    let err = block_on(api::dispatch(
        &host,
        SERVICE,
        "ensure_endpoint",
        json!({"session_id":"s1","idle_timeout_secs":60,"force_refresh":false}),
    ))
    .unwrap_err();
    assert_eq!(err.code, "boat_acp_route");
    assert!(err.message.contains("HTTP 404"));
    assert!(err.message.contains("not found"));
    let host_calls = host
        .http_log
        .lock()
        .unwrap()
        .iter()
        .filter(|(method, url, _)| method == "POST" && url.ends_with("/host"))
        .count();
    assert!(host_calls >= 2);
}

#[test]
fn hosted_route_verification_fails_fast_on_non_transient_http_status() {
    let host = FakeHost::default();
    configure_fast_route_policy(&host, 500);
    block_on(api::mount(&host)).unwrap();
    *host.health_responses.lock().unwrap() = vec![Ok(HttpResponse {
        status: 403,
        headers: BTreeMap::new(),
        body: "forbidden".to_owned(),
    })];
    let err = block_on(api::dispatch(
        &host,
        SERVICE,
        "ensure_endpoint",
        json!({"session_id":"s1","idle_timeout_secs":60,"force_refresh":false}),
    ))
    .unwrap_err();
    assert_eq!(err.code, "boat_acp_route");
    assert!(err.message.contains("HTTP 403"));
    assert_eq!(*host.health_calls.lock().unwrap(), 1);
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
