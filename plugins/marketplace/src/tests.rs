use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::marketplace::{
    InstallReq, InstalledRecord, PluginPackage, RemoveReq, SearchReq, SearchRes, SelfUpdateReq,
};
use nacho_contracts::services;
use nacho_contracts::storage::{
    KvDeleteReq, KvEntry, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
};
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiNode, UiSlot, UiSurface};
use serde_json::{Value, json};

use crate::api;
use crate::checksum::{decode_base64, encode_base64, sha256_hex, verify_sha256};
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::{ID, VERSION};
use crate::store;
use crate::surface;

type Bucket = BTreeMap<String, Value>;
type Store = BTreeMap<String, Bucket>;

#[derive(Default)]
struct FakeHost {
    storage: Mutex<Store>,
    files: Mutex<BTreeMap<String, String>>,
    kernel_calls: Mutex<Vec<String>>,
    surfaces: Mutex<Vec<UiSurface>>,
}

impl FakeHost {
    fn store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.storage
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn calls(&self) -> Vec<String> {
        self.kernel_calls
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn served(&self) -> Vec<UiSurface> {
        self.surfaces
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn serve(&self, url: &str, body: impl Into<String>) {
        self.files
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(url.to_owned(), body.into());
    }

    fn serve_index(&self, url: &str, packages: &[PluginPackage]) {
        let body = serde_json::to_string(&json!({ "packages": packages }));
        self.serve(url, body.unwrap_or_default());
    }

    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => self.kv_get(input),
            (services::STORAGE, "kv_put") => self.kv_put(input),
            (services::STORAGE, "kv_list") => self.kv_list(input),
            (services::STORAGE, "kv_delete") => self.kv_delete(input),
            (services::HTTP, "request") => self.http_request(input),
            (services::KERNEL_CONTROL, other) => self.kernel_call(other),
            (services::UI, "register_surface") => self.register_surface(input),
            _ => Err(HostError::new(
                "unknown",
                format!("unknown call {service}.{method}"),
            )),
        }
    }

    fn kv_get(&self, input: Value) -> Result<Value, HostError> {
        let request: KvGetReq = decode(input)?;
        let value = self
            .store()
            .get(&request.namespace)
            .and_then(|bucket| bucket.get(&request.key))
            .cloned();
        encode(&KvGetRes { value })
    }

    fn kv_put(&self, input: Value) -> Result<Value, HostError> {
        let request: KvPutReq = decode(input)?;
        self.store()
            .entry(request.namespace)
            .or_default()
            .insert(request.key, request.value);
        Ok(Value::Null)
    }

    fn kv_list(&self, input: Value) -> Result<Value, HostError> {
        let request: KvListReq = decode(input)?;
        let entries: Vec<KvEntry> = self
            .store()
            .get(&request.namespace)
            .map(|bucket| {
                bucket
                    .iter()
                    .filter(|(key, _)| key.starts_with(&request.prefix))
                    .map(|(key, value)| KvEntry {
                        key: key.clone(),
                        value: value.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        encode(&KvListRes { entries })
    }

    fn kv_delete(&self, input: Value) -> Result<Value, HostError> {
        let request: KvDeleteReq = decode(input)?;
        if let Some(bucket) = self.store().get_mut(&request.namespace) {
            bucket.remove(&request.key);
        }
        Ok(Value::Null)
    }

    fn http_request(&self, input: Value) -> Result<Value, HostError> {
        let request: nacho_contracts::http::HttpRequest = decode(input)?;
        let body = self
            .files
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&request.url)
            .cloned()
            .ok_or_else(|| HostError::new("http", format!("missing url {}", request.url)))?;
        encode(&json!({ "status": 200, "headers": {}, "body": body }))
    }

    fn kernel_call(&self, method: &str) -> Result<Value, HostError> {
        self.kernel_calls
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(method.to_owned());
        Ok(json!({ "ok": true }))
    }

    fn register_surface(&self, input: Value) -> Result<Value, HostError> {
        let surface: UiSurface = decode(input)?;
        self.surfaces
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(surface);
        Ok(Value::Null)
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

#[allow(clippy::unwrap_used)]
fn encode<T: serde::Serialize>(value: &T) -> Result<Value, HostError> {
    serde_json::to_value(value).map_err(|error| HostError::new("serialize", error.to_string()))
}

#[allow(clippy::unwrap_used)]
fn decode_error(error: serde_json::Error) -> HostError {
    HostError::new("decode", error.to_string())
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, HostError> {
    serde_json::from_value(value).map_err(decode_error)
}

#[allow(clippy::unwrap_used)]
fn call(host: &FakeHost, method: &str, input: Value) -> Result<Value, HostError> {
    block_on(api::dispatch(host, services::MARKETPLACE, method, input))
}

fn package(id: &str, version: &str, description: &str, bytes: &[u8]) -> PluginPackage {
    PluginPackage {
        id: id.to_owned(),
        version: version.to_owned(),
        description: description.to_owned(),
        sha256: sha256_hex(bytes),
        download_url: format!("mem://{id}.wasm.b64"),
        provides: Vec::new(),
        requires: Vec::new(),
    }
}

fn serve_package(host: &FakeHost, item: &PluginPackage, bytes: &[u8]) {
    host.serve(&item.download_url, encode_base64(bytes));
}

const INDEX_URL: &str = "mem://index.json";

#[test]
fn checksum_matches_known_vector_and_detects_tampering() {
    let digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert_eq!(sha256_hex(b"abc"), digest);
    assert!(verify_sha256(b"abc", digest));
    assert!(verify_sha256(b"abc", &digest.to_uppercase()));
    assert!(!verify_sha256(b"abd", digest));
    let encoded = encode_base64(b"abc");
    assert_eq!(decode_base64(&encoded).unwrap(), b"abc");
    assert_eq!(decode_base64("  ").unwrap(), Vec::<u8>::new());
}

#[test]
fn search_filters_by_id_and_description_case_insensitively() {
    let host = FakeHost::default();
    let greeter = package("example.greeter", "1.0.0", "Friendly greeting plugin", b"a");
    let other = package("demo.math", "0.1.0", "Arithmetic helpers", b"b");
    host.serve_index(INDEX_URL, &[greeter, other]);

    let request = SearchReq {
        query: "GREET".to_owned(),
        registry_url: Some(INDEX_URL.to_owned()),
    };
    let found: SearchRes =
        decode(call(&host, "search", encode(&request).unwrap()).unwrap()).unwrap();
    assert_eq!(found.packages.len(), 1);
    assert_eq!(found.packages[0].id, "example.greeter");

    let request = SearchReq {
        query: "arithmetic".to_owned(),
        registry_url: Some(INDEX_URL.to_owned()),
    };
    let found: SearchRes =
        decode(call(&host, "search", encode(&request).unwrap()).unwrap()).unwrap();
    assert_eq!(found.packages[0].id, "demo.math");

    let request = SearchReq {
        query: String::new(),
        registry_url: Some(INDEX_URL.to_owned()),
    };
    let found: SearchRes =
        decode(call(&host, "search", encode(&request).unwrap()).unwrap()).unwrap();
    assert_eq!(found.packages.len(), 2);
}

#[test]
fn install_verifies_checksum_and_persists_record() {
    let host = FakeHost::default();
    let wasm = b"marketplace-installed-wasm";
    let greeter = package("example.greeter", "1.0.0", "Greeting plugin", wasm);
    host.serve_index(INDEX_URL, std::slice::from_ref(&greeter));
    serve_package(&host, &greeter, wasm);

    let request = InstallReq {
        id: "example.greeter".to_owned(),
        registry_url: Some(INDEX_URL.to_owned()),
        package: None,
    };
    let record: InstalledRecord =
        decode(call(&host, "install", encode(&request).unwrap()).unwrap()).unwrap();
    assert_eq!(record.id, "example.greeter");
    assert_eq!(record.sha256, sha256_hex(wasm));
    assert_eq!(record.source_url, greeter.download_url);
    assert_eq!(host.calls(), vec!["load_plugin"]);
    assert_eq!(list_blocking(&host).unwrap().len(), 1);
    assert_eq!(host.served().len(), 1);

    let again: InstalledRecord =
        decode(call(&host, "install", encode(&request).unwrap()).unwrap()).unwrap();
    assert_eq!(again.id, "example.greeter");
    assert_eq!(host.calls(), vec!["load_plugin", "reload_plugin"]);
}

#[test]
fn install_rejects_tampered_checksum_before_kernel_call() {
    let host = FakeHost::default();
    let wasm = b"payload";
    let mut greeter = package("example.greeter", "1.0.0", "Greeting plugin", wasm);
    greeter.sha256 = "0".repeat(64);
    serve_package(&host, &greeter, wasm);
    let request = InstallReq {
        id: "example.greeter".to_owned(),
        registry_url: None,
        package: Some(greeter),
    };
    let error = call(&host, "install", encode(&request).unwrap()).unwrap_err();
    assert_eq!(error.code, "checksum_mismatch");
    assert!(host.calls().is_empty());
    assert_eq!(host.store().len(), 0);
}

#[test]
fn remove_unloads_plugin_and_deletes_record() {
    let host = FakeHost::default();
    let wasm = b"wasm";
    let greeter = package("example.greeter", "1.0.0", "Greeting plugin", wasm);
    serve_package(&host, &greeter, wasm);
    let request = InstallReq {
        id: "example.greeter".to_owned(),
        registry_url: None,
        package: Some(greeter),
    };
    let _ = call(&host, "install", encode(&request).unwrap()).unwrap();

    let remove = RemoveReq {
        id: "example.greeter".to_owned(),
    };
    let output = call(&host, "remove", encode(&remove).unwrap()).unwrap();
    assert_eq!(output, Value::Null);
    assert!(host.calls().contains(&"unload_plugin".to_owned()));
    assert_eq!(list_blocking(&host).unwrap().len(), 0);
}

#[test]
fn surface_exposes_tab_version_and_refresh_button() {
    let records = vec![InstalledRecord {
        id: "example.greeter".to_owned(),
        version: "1.0.0".to_owned(),
        sha256: sha256_hex(b"x"),
        source_url: "mem://x".to_owned(),
    }];
    let surface = surface::build(&records);
    assert_eq!(surface.id, "marketplace.panel");
    assert_eq!(surface.plugin_id, ID);
    assert_eq!(surface.service, services::MARKETPLACE);
    assert_eq!(
        surface.slot,
        UiSlot::InspectorTab {
            title: "Marketplace".to_owned()
        }
    );
    let badge = format!("v{VERSION}");
    assert!(contains_text(&surface.root, &badge));
    assert!(contains_text(&surface.root, "example.greeter"));
    assert!(has_refresh(&surface.root));
}

fn contains_text(node: &UiNode, needle: &str) -> bool {
    match node {
        UiNode::Column { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Card { children, .. } => {
            children.iter().any(|child| contains_text(child, needle))
        }
        UiNode::Text { value, .. } => value.contains(needle),
        UiNode::Badge { label, .. } => label.contains(needle),
        UiNode::KeyValue { key, value } => key.contains(needle) || value.contains(needle),
        _ => false,
    }
}

fn has_refresh(node: &UiNode) -> bool {
    match node {
        UiNode::Column { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Card { children, .. } => children.iter().any(has_refresh),
        UiNode::Button { action_id, .. } => action_id == "refresh",
        _ => false,
    }
}

#[test]
fn self_update_rejects_foreign_target_and_schedules_matching_one() {
    let host = FakeHost::default();
    let wasm = b"self-update-wasm";
    let foreign = package("example.greeter", "1.0.0", "Greeting plugin", wasm);
    serve_package(&host, &foreign, wasm);
    let request = SelfUpdateReq { package: foreign };
    let error = call(&host, "self_update", encode(&request).unwrap()).unwrap_err();
    assert_eq!(error.code, "invalid_target");

    let own = package(ID, "2.0.0", "Marketplace", wasm);
    serve_package(&host, &own, wasm);
    let request = SelfUpdateReq { package: own };
    let output = call(&host, "self_update", encode(&request).unwrap()).unwrap();
    assert_eq!(output["scheduled"], json!(true));
    assert_eq!(output["target_version"], json!("2.0.0"));
    assert_eq!(host.calls(), vec!["schedule_reload_plugin"]);
}

#[test]
fn ui_action_refresh_reregisters_surface_with_installed_records() {
    let host = FakeHost::default();
    let record = InstalledRecord {
        id: "example.greeter".to_owned(),
        version: "1.0.0".to_owned(),
        sha256: sha256_hex(b"x"),
        source_url: "mem://x".to_owned(),
    };
    block_on(store::put(&host, &record)).unwrap();
    let request = UiActionReq {
        surface_id: "marketplace.panel".to_owned(),
        plugin_id: ID.to_owned(),
        service: services::MARKETPLACE.to_owned(),
        action_id: "refresh".to_owned(),
        payload: Value::Null,
    };
    let response: UiActionRes =
        decode(call(&host, "ui_action", encode(&request).unwrap()).unwrap()).unwrap();
    assert!(response.ok);
    let surfaces = host.served();
    assert_eq!(surfaces.len(), 1);
    assert_eq!(surfaces[0].id, "marketplace.panel");
}

#[allow(clippy::unwrap_used)]
fn list_blocking(host: &FakeHost) -> Result<Vec<InstalledRecord>, HostError> {
    block_on(store::list(host))
}
