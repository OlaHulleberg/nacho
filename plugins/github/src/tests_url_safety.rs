#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use nacho_contracts::storage::{
    KvComparePutReq, KvDeleteReq, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};

#[derive(Default)]
struct UrlFakeHost {
    runtime: crate::test_runtime::Runtime,
    kv: Mutex<BTreeMap<(String, String), Value>>,
    http_calls: Mutex<Vec<(String, String)>>,
    responses: Mutex<VecDeque<(u16, Value)>>,
}

impl UrlFakeHost {
    fn take_urls(&self) -> Vec<String> {
        self.http_calls
            .lock()
            .unwrap()
            .drain(..)
            .map(|(_, url)| url)
            .collect()
    }

    fn handle_storage(&self, method: &str, input: Value) -> Result<Value, HostError> {
        match method {
            "kv_get" => {
                let req: KvGetReq = serde_json::from_value(input).unwrap();
                let value = self.kv.lock().unwrap().get(&(req.namespace, req.key)).cloned();
                Ok(serde_json::to_value(KvGetRes { value }).unwrap())
            }
            "kv_put" => {
                let req: KvPutReq = serde_json::from_value(input).unwrap();
                self.kv
                    .lock()
                    .unwrap()
                    .insert((req.namespace, req.key), req.value);
                Ok(Value::Null)
            }
            "kv_delete" => {
                let req: KvDeleteReq = serde_json::from_value(input).unwrap();
                self.kv.lock().unwrap().remove(&(req.namespace, req.key));
                Ok(Value::Null)
            }
            "kv_list" => {
                let req: KvListReq = serde_json::from_value(input).unwrap();
                let entries = self
                    .kv
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|((ns, key), _)| {
                        ns == &req.namespace && key.starts_with(&req.prefix)
                    })
                    .map(|((_, key), value)| nacho_contracts::storage::KvEntry {
                        key: key.clone(),
                        value: value.clone(),
                    })
                    .collect();
                Ok(serde_json::to_value(KvListRes { entries }).unwrap())
            }
            "kv_compare_put" => {
                let req: KvComparePutReq = serde_json::from_value(input).unwrap();
                let mut guard = self.kv.lock().unwrap();
                let current = guard
                    .get(&(req.write.namespace.clone(), req.write.key.clone()))
                    .cloned();
                if current != req.expected {
                    return Ok(Value::Bool(false));
                }
                guard.insert((req.write.namespace, req.write.key), req.write.value);
                Ok(Value::Bool(true))
            }
            _ => Err(HostError::new("unknown_method", method)),
        }
    }

    fn handle_http(&self, input: Value) -> Result<Value, HostError> {
        let req: HttpRequest = serde_json::from_value(input).unwrap();
        let (status, body) = if req.url.ends_with("/user") {
            (200, json!({"login": "octocat"}))
        } else {
            self.http_calls
                .lock()
                .unwrap()
                .push((req.method, req.url));
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or((200, json!([])))
        };
        Ok(serde_json::to_value(HttpResponse {
            status,
            headers: BTreeMap::new(),
            body: body.to_string(),
        })
        .unwrap())
    }
}

impl Host for UrlFakeHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let out = match service {
            services::STORAGE => self.handle_storage(method, input),
            services::RUNTIMES if method == "list" => Ok(crate::test_runtime::runtimes()),
            "test.runtime" if method == "integration_settings" => self
                .runtime
                .call(input, |request| self.handle_http(request)),
            services::ACCOUNTS if method == "register" => Ok(Value::Null),
            _ => Err(HostError::new("service_not_found", service)),
        };
        Box::pin(async move { out })
    }

    fn emit<'a>(&'a self, _topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

fn run<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

fn configured_host() -> UrlFakeHost {
    UrlFakeHost::default()
}

#[test]
fn file_path_traversal_and_control_chars_rejected_without_http_calls() {
    let host = configured_host();
    let bad_paths = [
        "",
        "/",
        "dir/",
        ".",
        "..",
        "../secret",
        "a/../b",
        "a/./b",
        "a//b",
        "a\\b",
        "a\0b",
    ];
    for bad in bad_paths {
        let get_err = run(api::dispatch(
            &host,
            services::GITHUB,
            "get_file",
            json!({ "owner": "octocat", "repo": "demo", "path": bad }),
        ))
        .unwrap_err();
        assert_eq!(get_err.code, "invalid_argument");

        let put_err = run(api::dispatch(
            &host,
            services::GITHUB,
            "put_file",
            json!({
                "owner": "octocat",
                "repo": "demo",
                "path": bad,
                "content": "hi",
                "message": "update"
            }),
        ))
        .unwrap_err();
        assert_eq!(put_err.code, "invalid_argument");
    }
    assert!(host.take_urls().is_empty());
}
