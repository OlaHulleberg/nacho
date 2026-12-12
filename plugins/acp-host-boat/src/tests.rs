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
    shell_branch: Mutex<Option<String>>,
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

    fn handle_http(&self, input: Value) -> Result<Value, HostError> {
        let req: HttpRequest = serde_json::from_value(input).unwrap();
        if req.url.ends_with("/health") {
            return self.handle_health_probe(&req);
        }
        *self.last_boat_timeout_ms.lock().unwrap() = req.timeout_ms;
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
        let body = if req.method == "POST" && req.url.ends_with("/sandboxes") {
            let payload: Value = serde_json::from_str(req.body.as_deref().unwrap_or("{}")).unwrap();
            assert_eq!(payload["name"], json!("Nacho ACP Proxy"));
            *self.created_count.lock().unwrap() += 1;
            json!({ "ok": true, "sandbox": { "id": "bx_acp_1", "state": "ready" } })
        } else if req.method == "GET" && req.url.ends_with("/sandboxes") {
            json!({ "ok": true, "sandboxes": self.listed_sandboxes.lock().unwrap().clone() })
        } else if req.method == "GET" && req.url.contains("/sandboxes/bx_acp_1") {
            json!({ "ok": true, "sandbox": { "id": "bx_acp_1", "state": "ready" } })
        } else if req.method == "GET" && req.url.contains("/sandboxes/bx_archived_1") {
            json!({ "ok": true, "sandbox": { "id": "bx_archived_1", "state": "archived" } })
        } else if req.url.ends_with("/host") {
            let payload: Value = serde_json::from_str(req.body.as_deref().unwrap_or("{}")).unwrap();
            assert_eq!(payload["public"], json!(true));
            json!({
                "ok": true,
                "url": "https://bx-acp-1-7430.on.boat.dev",
                "isProtected": false
            })
        } else if req.url.ends_with("/stop") {
            *self.stopped.lock().unwrap() = true;
            json!({ "ok": true })
        } else if req.url.ends_with("/resume") {
            *self.resumed.lock().unwrap() += 1;
            json!({ "ok": true })
        } else if req.url.ends_with("/commands") {
            json!({ "ok": true, "exitCode": 0, "stdout": "READY\n", "stderr": "" })
        } else {
            json!({ "ok": true })
        };
        encode(&HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: body.to_string(),
        })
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
            (services::SHELL_LOCAL, "run") => {
                let branch = self.shell_branch.lock().unwrap().clone();
                match branch {
                    Some(b) => Ok(json!({ "exit_code": 0, "stdout": format!("{b}\n"), "stderr": "" })),
                    None => Ok(json!({ "exit_code": 1, "stdout": "", "stderr": "" })),
                }
            }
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
fn release_install_script_uses_prebuilt_binary_and_low_memory_fallback() {
    let host = FakeHost::default();
    let release_cfg = api::BoatAcpConfig {
        proxy_channel: Some("release".to_owned()),
        ..api::BoatAcpConfig::default()
    };
    let release_spec = block_on(crate::provision::resolve_install_spec(
        &host,
        &release_cfg,
        false,
    ));
    assert_eq!(release_spec.source_refs, vec!["main".to_owned()]);
    assert!(
        release_spec
            .binary_urls
            .iter()
            .any(|u| u.contains("acp-proxy-latest"))
    );
    let script = crate::provision::build_install_script(&release_spec);
    assert!(!script.contains("pkill -f"));
    assert!(script.contains("pkill -x"));
    assert!(script.contains("CARGO_BUILD_JOBS=1"));
    assert!(script.contains("CARGO_PROFILE_DEV_DEBUG=0"));
    assert!(script.contains("flock 9"));
    assert!(!script.contains("--release"));

    let src_spec = block_on(crate::provision::resolve_install_spec(
        &host,
        &release_cfg,
        true,
    ));
    let src_only = crate::provision::build_install_script(&src_spec);
    assert!(!src_only.contains("releases/latest"));
    assert!(!src_only.contains("acp-proxy-latest"));
    assert_eq!(
        crate::provision::parse_probe(""),
        crate::provision::ProxyProbe::Missing
    );
    assert_eq!(
        crate::provision::parse_probe("READY\n"),
        crate::provision::ProxyProbe::Ready
    );
}

#[test]
fn dev_channel_uses_local_branch_and_recovers_from_504_unresponsive() {
    let host = FakeHost::default();
    *host.shell_branch.lock().unwrap() = Some("feat/my-dev-branch".to_owned());
    let dev_cfg = api::BoatAcpConfig {
        proxy_channel: Some("dev".to_owned()),
        proxy_binary_url: Some("https://example.test/proxy-{arch}".to_owned()),
        ..api::BoatAcpConfig::default()
    };
    let spec = block_on(crate::provision::resolve_install_spec(&host, &dev_cfg, false));
    assert!(!spec.use_cache_stamp);
    assert_eq!(spec.binary_urls, vec!["https://example.test/proxy-{arch}".to_owned()]);
    assert_eq!(
        spec.source_refs,
        vec!["feat/my-dev-branch".to_owned(), "main".to_owned()]
    );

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
    assert!(cmds.iter().any(|c| c.contains("Authorization: Bearer $NACHO_ACP_TOKEN")));
}
