use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::services;
use nacho_sdk::poll_once;
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture, Progress};
use crate::manifest::SERVICE;

#[derive(Default)]
pub(super) struct MockHost {
    live: Progress,
    storage: Mutex<BTreeMap<String, Value>>,
    responses: Mutex<BTreeMap<String, Value>>,
    live_plugins: Mutex<BTreeMap<String, String>>,
    requested: Mutex<Vec<String>>,
}

impl MockHost {
    pub(super) fn serve(&self, url: &str, status: u16, headers: Value, body: &str) {
        let response = json!({ "status": status, "headers": headers, "body": body });
        self.responses
            .lock()
            .unwrap()
            .insert(url.to_owned(), response);
    }

    pub(super) fn requested(&self) -> Vec<String> {
        self.requested.lock().unwrap().clone()
    }

    pub(super) fn run(&self, method: &str, input: Value) -> Result<Value, HostError> {
        poll_once(api::dispatch(self, SERVICE, method, input)).unwrap()
    }

    fn store(&self, method: &str, input: &Value) -> Value {
        let key = format!("{}/{}", input["namespace"], input["key"]);
        let mut storage = self.storage.lock().unwrap();
        match method {
            "kv_get" => json!({ "value": storage.get(&key) }),
            "kv_put" => {
                storage.insert(key, input["value"].clone());
                Value::Null
            }
            _ => {
                storage.remove(&key);
                Value::Null
            }
        }
    }

    fn request(&self, input: &Value) -> Result<Value, HostError> {
        let url = input["url"].as_str().unwrap().to_owned();
        self.requested.lock().unwrap().push(url.clone());
        let responses = self.responses.lock().unwrap();
        let response = responses.get(&url).cloned();
        response.ok_or_else(|| HostError::new("http", format!("unexpected request {url}")))
    }

    fn control(&self, method: &str) -> Result<Value, HostError> {
        let mut live = self.live_plugins.lock().unwrap();
        match method {
            "status" => {
                let plugins: Vec<Value> = live
                    .iter()
                    .map(|(id, version)| json!({ "id": id, "version": version }))
                    .collect();
                Ok(json!({ "contracts_version": "", "plugins": plugins }))
            }
            "list_persisted" => {
                let plugins: Vec<Value> = live
                    .keys()
                    .map(|id| json!({ "plugin_id": id, "sha256": "", "size_bytes": 0 }))
                    .collect();
                Ok(json!({ "contracts_version": "", "plugins": plugins }))
            }
            "load_plugin" => {
                live.insert("nacho.demo".to_owned(), "4.5.6".to_owned());
                Ok(json!({ "plugin_id": "nacho.demo", "reloaded": false }))
            }
            other => Err(HostError::new("unknown_method", other)),
        }
    }
}

impl Host for MockHost {
    fn live(&self) -> &Progress {
        &self.live
    }

    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async move {
            match service {
                services::STORAGE => Ok(self.store(method, &input)),
                services::HTTP => self.request(&input),
                services::KERNEL_CONTROL => self.control(method),
                other => Err(HostError::new("unknown_service", other)),
            }
        })
    }

    fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}
