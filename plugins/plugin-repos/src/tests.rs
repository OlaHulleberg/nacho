use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use nacho_contracts::http::HttpRequest;
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvPutReq};
use serde_json::{Value, json};

use crate::api;
use crate::crypto;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::SERVICE;
use crate::model::{
    CatalogStatus, PluginReposStateRes, RepoIndexPayload, RepoMeta, RepoPluginEntry,
    SignedRepoIndex,
};

#[derive(Default)]
struct FakeHost {
    store: Mutex<BTreeMap<(String, String), Value>>,
    http: Mutex<BTreeMap<String, (u16, String)>>,
    kernel_status: Mutex<Value>,
    loaded: Mutex<Vec<String>>,
    scheduled: Mutex<Vec<String>>,
    reverted: Mutex<Vec<String>>,
}

impl FakeHost {
    fn set_http(&self, url: &str, status: u16, body: String) {
        self.http
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(url.to_owned(), (status, body));
    }

    fn set_kernel_status(&self, status: Value) {
        *self.kernel_status.lock().unwrap_or_else(|e| e.into_inner()) = status;
    }

    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match service {
            services::STORAGE => self.handle_storage(method, input),
            services::HTTP => self.handle_http(input),
            services::KERNEL_CONTROL => self.handle_kernel(method, input),
            _ => Err(HostError::new("unknown", format!("{service}.{method}"))),
        }
    }

    fn handle_storage(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "kv_get" => {
                let req: KvGetReq = serde_json::from_value(input).map_err(err)?;
                let val = self
                    .store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&(req.namespace, req.key))
                    .cloned();
                Ok(json!({ "value": val }))
            }
            "kv_put" => {
                let req: KvPutReq = serde_json::from_value(input).map_err(err)?;
                self.store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert((req.namespace, req.key), req.value);
                Ok(Value::Null)
            }
            "kv_delete" => {
                let req: KvDeleteReq = serde_json::from_value(input).map_err(err)?;
                self.store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&(req.namespace, req.key));
                Ok(Value::Null)
            }
            _ => Err(HostError::new("unknown", format!("storage.{method}"))),
        }
    }

    fn handle_http(&self, input: Value) -> Result<Value, HostError> {
        let req: HttpRequest = serde_json::from_value(input).map_err(err)?;
        let map = self.http.lock().unwrap_or_else(|e| e.into_inner());
        let Some((status, body)) = map.get(&req.url) else {
            return Ok(json!({ "status": 404, "headers": {}, "body": "not found" }));
        };
        Ok(json!({ "status": status, "headers": {}, "body": body }))
    }

    fn handle_kernel(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "status" => {
                let status = self
                    .kernel_status
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if status.is_null() {
                    Ok(json!({
                        "contracts_version": "0.1.0",
                        "plugins": [
                            { "id": "nacho.ui.sidebar", "version": "0.1.0" },
                            { "id": "nacho.plugin-repos", "version": "0.1.0" }
                        ]
                    }))
                } else {
                    Ok(status)
                }
            }
            "list_persisted" => Ok(json!({ "contracts_version": "0.1.0", "plugins": [] })),
            "load_plugin" => {
                let b64 = input["wasm_base64"].as_str().unwrap_or_default().to_owned();
                self.loaded.lock().unwrap_or_else(|e| e.into_inner()).push(b64);
                Ok(json!({ "plugin_id": "loaded", "reloaded": false }))
            }
            "schedule_reload_plugin" => {
                let id = input["plugin_id"].as_str().unwrap_or_default().to_owned();
                self.scheduled.lock().unwrap_or_else(|e| e.into_inner()).push(id);
                Ok(json!({ "scheduled": true }))
            }
            "revert_plugin" => {
                let id = input["plugin_id"].as_str().unwrap_or_default().to_owned();
                self.reverted.lock().unwrap_or_else(|e| e.into_inner()).push(id);
                Ok(json!({ "reverted": true }))
            }
            _ => Err(HostError::new("unknown", format!("kernel.{method}"))),
        }
    }
}

impl Host for FakeHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let result = self.handle(service, method, input);
        Box::pin(async move { result })
    }

    fn emit<'a>(&'a self, _topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

fn err(error: impl std::fmt::Display) -> HostError {
    HostError::new("test", error.to_string())
}

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
    }
}

fn sign_test_index(seed: [u8; 32], repo_url: &str, plugins: Vec<RepoPluginEntry>) -> (String, String) {
    let key = SigningKey::from_bytes(&seed);
    let pub_bytes = key.verifying_key().to_bytes();
    let payload = RepoIndexPayload {
        format_version: 1,
        repo: RepoMeta {
            name: "Community Repo".to_owned(),
            description: "Third party repo".to_owned(),
            url: repo_url.to_owned(),
            public_key: crypto::encode_hex(&pub_bytes),
        },
        generated_at: "1795970000".to_owned(),
        plugins,
    };
    let canonical = serde_json::to_vec(&payload).expect("canonical");
    let sig = key.sign(&canonical);
    let signed = SignedRepoIndex {
        format_version: payload.format_version,
        repo: payload.repo,
        generated_at: payload.generated_at,
        plugins: payload.plugins,
        signature: crypto::encode_hex(&sig.to_bytes()),
    };
    (
        serde_json::to_string(&signed).expect("json"),
        crypto::fingerprint(&pub_bytes),
    )
}

fn plugin_entry(id: &str, version: &str, min_contracts: &str, wasm_bytes: &[u8]) -> RepoPluginEntry {
    RepoPluginEntry {
        id: id.to_owned(),
        name: id.to_owned(),
        version: version.to_owned(),
        summary: "Test plugin".to_owned(),
        category: "ui".to_owned(),
        provides: vec![],
        requires: vec![],
        min_contracts_version: min_contracts.to_owned(),
        wasm_url: format!("https://github.com/example/repo/releases/download/v{version}/{id}.wasm"),
        sha256: crypto::sha256_hex(wasm_bytes),
        size_bytes: wasm_bytes.len() as u64,
        source_url: "https://github.com/example/repo".to_owned(),
    }
}

#[test]
fn adds_verifies_and_installs_signed_plugin_and_rejects_tampering() {
    let host = FakeHost::default();
    let wasm = b"\0asm\x01\0\0\0test-plugin-bytes";
    let entry = plugin_entry("nacho.ui.sidebar", "0.2.0", "0.1.0", wasm);
    let (index_json, fp) = sign_test_index([7u8; 32], "https://repo.example.test", vec![entry.clone()]);
    host.set_http("https://repo.example.test/index.json", 200, index_json);
    host.set_http(&entry.wasm_url, 200, STANDARD.encode(wasm));

    let added: PluginReposStateRes = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            SERVICE,
            "add_repo",
            json!({ "url": "https://repo.example.test", "fingerprint": fp }),
        ))
        .expect("add repo"),
    )
    .expect("decode");
    assert_eq!(added.sources.len(), 2);
    assert_eq!(added.updates_available, 1);
    assert_eq!(added.catalog[0].status, CatalogStatus::UpdateAvailable);

    let installed: PluginReposStateRes = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            SERVICE,
            "install_plugin",
            json!({ "plugin_id": "nacho.ui.sidebar" }),
        ))
        .expect("install"),
    )
    .expect("decode");
    assert_eq!(installed.updates_available, 0);
    assert_eq!(installed.catalog[0].status, CatalogStatus::Installed);
    assert_eq!(host.loaded.lock().expect("loaded").len(), 1);

    host.set_http(&entry.wasm_url, 200, STANDARD.encode(b"tampered-wasm"));
    let tampered = block_on(api::dispatch(
        &host,
        SERVICE,
        "install_plugin",
        json!({ "plugin_id": "nacho.ui.sidebar" }),
    ));
    assert!(tampered.is_err());
}

#[test]
fn rejects_bad_signature_and_incompatible_host() {
    let host = FakeHost::default();
    let wasm = b"\0asm\x01\0\0\0self-update";
    let future_entry = plugin_entry("nacho.future", "1.0.0", "9.0.0", wasm);
    let (index_json, _) =
        sign_test_index([9u8; 32], "https://community.example.test", vec![future_entry]);
    let bad_json = index_json.replace("Community Repo", "Evil Repo");
    host.set_http("https://evil.example.test/index.json", 200, bad_json);
    assert!(
        block_on(api::dispatch(
            &host,
            SERVICE,
            "add_repo",
            json!({ "url": "https://evil.example.test" }),
        ))
        .is_err()
    );

    host.set_http("https://community.example.test/index.json", 200, index_json);
    let state: PluginReposStateRes = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            SERVICE,
            "add_repo",
            json!({ "url": "https://community.example.test" }),
        ))
        .expect("add community"),
    )
    .expect("decode");
    assert_eq!(state.catalog[0].status, CatalogStatus::Incompatible);
    assert!(
        block_on(api::dispatch(
            &host,
            SERVICE,
            "install_plugin",
            json!({ "plugin_id": "nacho.future" }),
        ))
        .is_err()
    );
}

#[test]
fn self_updates_via_schedule_and_allows_removing_official_repo() {
    let host = FakeHost::default();
    let wasm = b"\0asm\x01\0\0\0self-update";
    let self_entry = plugin_entry("nacho.plugin-repos", "0.2.0", "0.1.0", wasm);
    let (index_json, _) = sign_test_index(
        [11u8; 32],
        "https://community.example.test",
        vec![self_entry.clone()],
    );
    host.set_http("https://community.example.test/index.json", 200, index_json);
    host.set_http(&self_entry.wasm_url, 200, STANDARD.encode(wasm));
    let _ = block_on(api::dispatch(
        &host,
        SERVICE,
        "add_repo",
        json!({ "url": "https://community.example.test" }),
    ))
    .expect("add");
    let _ = block_on(api::dispatch(
        &host,
        SERVICE,
        "install_plugin",
        json!({ "plugin_id": "nacho.plugin-repos" }),
    ))
    .expect("self update");
    assert_eq!(
        host.scheduled.lock().expect("scheduled").as_slice(),
        &["nacho.plugin-repos"]
    );
    host.set_kernel_status(json!({ "contracts_version": "0.1.0", "plugins": [] }));
    let _ = block_on(api::dispatch(
        &host,
        SERVICE,
        "remove_repo",
        json!({ "repo_id": "nacho-official" }),
    ))
    .expect("remove official");
    let after: PluginReposStateRes = serde_json::from_value(
        block_on(api::dispatch(&host, SERVICE, "get_state", Value::Null)).expect("state"),
    )
    .expect("decode");
    assert!(after.sources.iter().all(|src| src.id != "nacho-official"));
}
