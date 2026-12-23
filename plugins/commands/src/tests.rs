#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::commands::{CommandDef, RegisterCommandReq};
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvEntry, KvListReq, KvListRes, KvPutReq};
use serde_json::Value;

use crate::api;
use crate::host::{Host, HostError, HostFuture, decode, encode};

#[derive(Default)]
struct FakeHost {
    storage: Mutex<BTreeMap<(String, String), Value>>,
    emitted: Mutex<Vec<String>>,
    owners: Mutex<BTreeMap<String, Result<Value, HostError>>>,
    owner_calls: Mutex<Vec<(String, String, Value)>>,
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_put") => self.put(input),
            (services::STORAGE, "kv_delete") => self.delete(input),
            (services::STORAGE, "kv_list") => self.list(input),
            _ => self.owner(service, method, input),
        }
    }

    fn put(&self, input: Value) -> Result<Value, HostError> {
        let request: KvPutReq = decode(input)?;
        self.storage
            .lock()
            .unwrap()
            .insert((request.namespace, request.key), request.value);
        Ok(Value::Null)
    }

    fn delete(&self, input: Value) -> Result<Value, HostError> {
        let request: KvDeleteReq = decode(input)?;
        self.storage
            .lock()
            .unwrap()
            .remove(&(request.namespace, request.key));
        Ok(Value::Null)
    }

    fn list(&self, input: Value) -> Result<Value, HostError> {
        let request: KvListReq = decode(input)?;
        let entries = self
            .storage
            .lock()
            .unwrap()
            .iter()
            .filter(|((namespace, key), _)| {
                namespace == &request.namespace && key.starts_with(&request.prefix)
            })
            .map(|((_, key), value)| KvEntry {
                key: key.clone(),
                value: value.clone(),
            })
            .collect();
        encode(&KvListRes { entries })
    }

    fn owner(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        self.owner_calls
            .lock()
            .unwrap()
            .push((service.to_owned(), method.to_owned(), input));
        self.owners
            .lock()
            .unwrap()
            .get(service)
            .cloned()
            .unwrap_or_else(|| {
                Err(HostError::new(
                    "service_not_found",
                    format!("service '{service}' not found"),
                ))
            })
    }

    fn stored_keys(&self) -> Vec<String> {
        self.storage
            .lock()
            .unwrap()
            .keys()
            .map(|(_, key)| key.clone())
            .collect()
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

    fn emit<'a>(&'a self, topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.emitted.lock().unwrap().push(topic.to_owned());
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

fn call(host: &FakeHost, method: &str, input: Value) -> Result<Value, HostError> {
    block_on(api::dispatch(host, services::COMMANDS, method, input))
}

fn register(
    host: &FakeHost,
    plugin_id: &str,
    name: &str,
    service: &str,
) -> Result<Value, HostError> {
    let request = RegisterCommandReq {
        plugin_id: plugin_id.to_owned(),
        service: service.to_owned(),
        def: CommandDef {
            name: name.to_owned(),
            description: "a command".to_owned(),
        },
    };
    call(host, "register_command", encode(&request).unwrap())
}

#[test]
fn another_plugin_cannot_take_a_registered_name() {
    let host = FakeHost::default();
    register(&host, "plugin.one", "go", "service.one").unwrap();
    let error = register(&host, "plugin.two", "go", "service.two").unwrap_err();
    assert_eq!(error.code, "command_taken");
    register(&host, "plugin.two", "other", "service.two").unwrap();
    assert_eq!(
        host.stored_keys(),
        vec!["plugin.one::go".to_owned(), "plugin.two::other".to_owned()]
    );
}
