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
    listed_sandboxes: Mutex<Vec<Value>>,
    created_count: Mutex<usize>,
}

impl FakeHost {
    fn handle_http(&self, input: Value) -> Result<Value, HostError> {
        let req: HttpRequest = serde_json::from_value(input).unwrap();
        let body = if req.method == "POST" && req.url.ends_with("/sandboxes") {
            let payload: Value = serde_json::from_str(req.body.as_deref().unwrap_or("{}")).unwrap();
            assert_eq!(payload["name"], json!("Nacho ACP Proxy"));
            *self.created_count.lock().unwrap() += 1;
            json!({ "ok": true, "sandbox": { "id": "bx_acp_1", "state": "ready" } })
        } else if req.method == "GET" && req.url.ends_with("/sandboxes") {
            json!({ "ok": true, "sandboxes": self.listed_sandboxes.lock().unwrap().clone() })
        } else if req.method == "GET" && req.url.contains("/sandboxes/bx_acp_1") {
            json!({ "ok": true, "sandbox": { "id": "bx_acp_1", "state": "ready" } })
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
            })
            .unwrap(),
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(ep2.headers.get("authorization"), Some(&auth));

    let _ = block_on(api::dispatch(&host, SERVICE, "sleep", Value::Null)).unwrap();
    assert!(*host.stopped.lock().unwrap());
    let script = crate::provision::build_install_script(true);
    assert!(!script.contains("pkill -f"));
    assert!(script.contains("pkill -x"));
    let src_only = crate::provision::build_install_script(false);
    assert!(!src_only.contains("releases/latest"));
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
        })
        .unwrap(),
    ))
    .unwrap();
    assert_eq!(*fresh.created_count.lock().unwrap(), 0);
}
