use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvEntry, KvListReq, KvListRes, KvPutReq};
use nacho_contracts::ui::{RegisterUiProviderReq, UiNode, UiSurface, UiTone};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};

type Store = BTreeMap<String, BTreeMap<String, Value>>;
#[derive(Default)]
struct FakeHost {
    storage: Mutex<Store>,
    renders: Mutex<BTreeMap<String, Value>>,
}

impl FakeHost {
    fn store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.storage
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_put") => self.kv_put(input),
            (services::STORAGE, "kv_list") => self.kv_list(input),
            (services::STORAGE, "kv_delete") => self.kv_delete(input),
            (_, "render_ui") => self.render_ui(service),
            _ => Err(HostError::new("unknown", "unknown call")),
        }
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
        let entries = self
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
        Ok(encode(&KvListRes { entries }))
    }

    fn kv_delete(&self, input: Value) -> Result<Value, HostError> {
        let request: KvDeleteReq = decode(input)?;
        if let Some(bucket) = self.store().get_mut(&request.namespace) {
            bucket.remove(&request.key);
        }
        Ok(Value::Null)
    }

    fn render_ui(&self, service: &str) -> Result<Value, HostError> {
        match self
            .renders
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(service)
        {
            Some(value) => Ok(value.clone()),
            None => Err(HostError::new("render_failed", "provider failed")),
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
fn encode<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap()
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, HostError> {
    serde_json::from_value(value).map_err(|error| HostError::new("decode", error.to_string()))
}

#[allow(clippy::unwrap_used)]
fn call(host: &FakeHost, method: &str, input: Value) -> Value {
    block_on(api::dispatch(host, services::UI, method, input)).unwrap()
}

fn surface(id: &str, plugin_id: &str, priority: i32) -> UiSurface {
    UiSurface {
        id: id.to_owned(),
        plugin_id: plugin_id.to_owned(),
        service: "service.demo".to_owned(),
        priority,
        root: UiNode::Text {
            value: "hello".to_owned(),
            tone: UiTone::Default,
            bold: false,
        },
    }
}

fn provider(host: &FakeHost, id: &str, service: &str, priority: i32) {
    let request = RegisterUiProviderReq {
        id: id.to_owned(),
        plugin_id: "shell".to_owned(),
        service: service.to_owned(),
        priority,
        scoped_invalidation: false,
    };
    call(host, "register_provider", encode(&request));
}

#[test]
fn snapshot_preserves_resize_and_dictation_actions_from_window_provider() {
    let host = FakeHost::default();
    provider(&host, "window", "test.shell", 1);
    let mut window = encode(&surface("window", "shell", 1));
    window["root"] = json!({
        "type":"box",
        "style":{"width":252,"key":"pane","resize_width":{
            "min_px":200,"max_px":480,"min_remaining_px":400,"default_px":252,
            "on_resize":{"service":"test.shell","action_id":"resize"}
        }},
        "children":[{
            "type":"composer","field_id":"prompt","action_id":"send",
            "dictation":{"transcribe":{"service":"test.voice","action_id":"transcribe"}}
        }]
    });
    host.renders
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert("test.shell".into(), window);
    let root = &call(&host, "get_snapshot", json!({"include_surfaces":false}))["root"];
    assert_eq!(
        root["style"]["resize_width"]["on_resize"]["action_id"],
        "resize"
    );
    assert_eq!(
        root["children"][0]["dictation"]["transcribe"]["action_id"],
        "transcribe"
    );
}
