mod account_tests;
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::llm::{CompleteReq, CompleteRes};
use nacho_contracts::providers::{KeySource, ProviderPreset, ProviderStateRes};
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvListReq, KvPutReq};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture};
use crate::manifest::SERVICE;

#[derive(Default)]
struct FakeHost {
    store: Mutex<BTreeMap<(String, String), Value>>,
    status_override: Mutex<Option<Value>>,
    llm_reply: Mutex<Option<Result<CompleteRes, HostError>>>,
    llm_requests: Mutex<Vec<CompleteReq>>,
    catalog_vision: Mutex<BTreeMap<(String, String), bool>>,
    catalog_windows: Mutex<BTreeMap<(String, String), u32>>,
    catalog_request: Mutex<Option<Value>>,
    catalog_refresh_requests: Mutex<Vec<Value>>,
    emitted: Mutex<Vec<String>>,
    list_models_replies: Mutex<BTreeMap<String, Result<Value, HostError>>>,
    list_models_calls: Mutex<Vec<String>>,
    list_models_batch_replies: Mutex<BTreeMap<String, Result<Value, HostError>>>,
    list_models_batch_calls: Mutex<Vec<(String, Value)>>,
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => self.kv_get(input),
            (services::STORAGE, "kv_put") => self.kv_put(input),
            (services::STORAGE, "kv_delete") => self.kv_delete(input),
            (services::STORAGE, "kv_list") => self.kv_list(input),
            (services::KERNEL_CONTROL, "status") => Ok(self.status()),
            (services::LLM, "complete") => self.complete(input),
            (services::MODEL_CATALOG, "lookup") => self.catalog_lookup(input),
            (services::MODEL_CATALOG, "refresh") => self.catalog_refresh(input),
            (_, "list_models") => self.list_models(input),
            (_, "list_models_batch") => self.list_models_batch(service, input),
            _ => Err(HostError::new("unknown", "unknown call")),
        }
    }

    fn catalog_refresh(&self, input: Value) -> Result<Value, HostError> {
        self.catalog_refresh_requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(input.clone());
        let defer = input.get("defer").and_then(Value::as_bool).unwrap_or(false);
        Ok(json!({
            "fetched": !defer,
            "provider_count": 0,
            "scheduled": defer,
        }))
    }

    fn list_models_batch(&self, service: &str, input: Value) -> Result<Value, HostError> {
        self.list_models_batch_calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((service.to_owned(), input));
        let reply = self
            .list_models_batch_replies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(service)
            .cloned();
        reply.unwrap_or_else(|| {
            Err(HostError::new(
                "unknown_method",
                format!("unsupported call {service}.list_models_batch"),
            ))
        })
    }

    fn list_models(&self, input: Value) -> Result<Value, HostError> {
        let provider_id = input
            .get("provider_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.list_models_calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(provider_id.clone());
        let reply = self
            .list_models_replies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&provider_id)
            .cloned();
        reply.unwrap_or_else(|| Err(HostError::new("unknown", "no list_models reply")))
    }

    fn catalog_lookup(&self, input: Value) -> Result<Value, HostError> {
        *self.catalog_request.lock().unwrap_or_else(|e| e.into_inner()) = Some(input.clone());
        let provider_id = input
            .get("provider_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let model = input
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let map = self
            .catalog_vision
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let key = (provider_id, model);
        let window = self
            .catalog_windows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .copied();
        let capabilities = (map.contains_key(&key) || window.is_some())
            .then(|| json!({ "vision": map.get(&key), "context_window": window }));
        Ok(json!({ "capabilities": capabilities }))
    }

    fn kv_get(&self, input: Value) -> Result<Value, HostError> {
        let request: KvGetReq = decode(input)?;
        let store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let value = store.get(&(request.namespace, request.key)).cloned();
        Ok(json!({ "value": value }))
    }

    fn kv_put(&self, input: Value) -> Result<Value, HostError> {
        let request: KvPutReq = decode(input)?;
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert((request.namespace, request.key), request.value);
        Ok(Value::Null)
    }

    fn kv_delete(&self, input: Value) -> Result<Value, HostError> {
        let request: KvDeleteReq = decode(input)?;
        self.store
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&(request.namespace, request.key));
        Ok(Value::Null)
    }

    fn kv_list(&self, input: Value) -> Result<Value, HostError> {
        let request: KvListReq = decode(input)?;
        let store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let entries: Vec<Value> = store
            .iter()
            .filter(|((namespace, key), _)| {
                namespace == &request.namespace && key.starts_with(&request.prefix)
            })
            .map(|((_, key), value)| json!({ "key": key, "value": value }))
            .collect();
        Ok(json!({ "entries": entries }))
    }

    fn status(&self) -> Value {
        if let Some(status) = self
            .status_override
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        {
            return status;
        }
        let store = self.store.lock().unwrap_or_else(|error| error.into_inner());
        let mut plugins = Vec::new();
        let mut services = Vec::new();
        for ((namespace, _), value) in store.iter() {
            if namespace != "providers_reg" {
                continue;
            }
            if let Ok(preset) = serde_json::from_value::<ProviderPreset>(value.clone()) {
                if !preset.plugin_id.is_empty() {
                    plugins.push(json!({ "id": preset.plugin_id }));
                }
                if !preset.service.is_empty() {
                    services.push(preset.service);
                }
            }
        }
        json!({ "plugins": plugins, "active_services": services })
    }

    fn complete(&self, input: Value) -> Result<Value, HostError> {
        let request: CompleteReq = decode(input)?;
        self.llm_requests
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(request);
        let reply = self
            .llm_reply
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        match reply {
            Some(Ok(response)) => Ok(encode(&response)?),
            Some(Err(error)) => Err(error),
            None => Err(HostError::new("llm", "no reply configured")),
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

    fn emit<'a>(&'a self, topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.emitted
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(topic.to_owned());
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

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, HostError> {
    serde_json::from_value(value).map_err(|error| HostError::new("decode", error.to_string()))
}

fn encode<T: serde::Serialize>(value: &T) -> Result<Value, HostError> {
    serde_json::to_value(value).map_err(|error| HostError::new("encode", error.to_string()))
}

fn preset(id: &str, requires_key: bool) -> ProviderPreset {
    ProviderPreset {
        id: id.to_owned(),
        plugin_id: format!("nacho.provider.{id}"),
        service: format!("service.provider.{id}"),
        label: format!("{id} label"),
        icon: None,
        protocol: "openai-compatible".to_owned(),
        default_base_url: format!("https://{id}.test/v1"),
        requires_key,
        env_var: None,
        models: vec!["m-one".to_owned(), "m-two".to_owned()],
        fast_models: Vec::new(),
        fast_text_ready: false,
        model_labels: BTreeMap::new(),
        key_source: if requires_key {
            KeySource::Missing
        } else {
            KeySource::NotRequired
        },
        base_url_override: None,
        masked_key: None,
        model_reasoning_levels: Default::default(),
        model_reasoning_options: Default::default(),
        model_service_tiers: Default::default(),
        model_audio: Default::default(),
        model_vision: Default::default(),
        supported_permission_modes: Vec::new(),
    }
}

#[allow(clippy::expect_used)]
fn dispatch(host: &FakeHost, method: &str, input: Value) -> Value {
    block_on(api::dispatch(host, SERVICE, method, input)).expect("dispatch")
}

fn register(host: &FakeHost, preset: ProviderPreset) {
    let _ = dispatch(host, "register_provider", json!({ "preset": preset }));
}

#[allow(clippy::expect_used)]
fn save(
    host: &FakeHost,
    provider_id: &str,
    api_key: Option<&str>,
    base_url: Option<&str>,
    model: Option<&str>,
) -> ProviderStateRes {
    let request = json!({
        "provider_id": provider_id,
        "api_key": api_key,
        "base_url": base_url,
        "model": model
    });
    serde_json::from_value(dispatch(host, "save_provider", request)).expect("saved state")
}

#[test]
fn refreshed_preset_replaces_stale_audio_for_the_same_model() -> Result<(), HostError> {
    let host = FakeHost::default();
    let mut provider = preset("native-voice", false);
    register(&host, provider.clone());
    dispatch(
        &host,
        "select_model",
        json!({"provider_id": provider.id, "model": "m-one"}),
    );

    for supported in [true, false] {
        let stale = crate::store::ProviderConfig {
            fetched_models: provider.models.clone(),
            fetched_audio: [("m-one".into(), !supported)].into(),
            models_synced: true,
            models_synced_at_ms: crate::sync::now_ms(),
            ..Default::default()
        };
        block_on(crate::store::save_config(&host, &provider.id, None, &stale))?;
        provider.model_audio.insert("m-one".into(), supported);
        register(&host, provider.clone());
        let state = dispatch(&host, "get_state", Value::Null);
        assert_eq!(state["active_supports_audio"], supported);
        let resolved = dispatch(&host, "resolve_model", Value::Null);
        assert_eq!(resolved["supports_audio"], supported);
    }
    Ok(())
}

#[test]
fn speed_is_model_scoped_and_refresh_can_revoke_it() {
    let host = FakeHost::default();
    let mut provider = preset("speed", false);
    provider.model_service_tiers.insert(
        "m-one".into(),
        vec![nacho_contracts::providers::ServiceTier {
            id: "rapid".into(),
            label: "Rapid".into(),
            description: String::new(),
            is_default: false,
        }],
    );
    register(&host, provider.clone());
    let request = json!({"provider_id": "speed", "model": "m-one", "service_tier": "rapid"});
    let selected = dispatch(&host, "select_model", request.clone());
    assert_eq!(selected["active_service_tier"], "rapid");
    dispatch(&host, "set_reasoning", json!({}));
    let resolve = |value| dispatch(&host, "resolve_model", value)["config"]["service_tier"].clone();
    assert_eq!(resolve(Value::Null), "rapid");
    assert_eq!(resolve(request.clone()), "rapid");
    assert_eq!(
        resolve(json!({"provider_id":"speed","model":"m-one"})),
        Value::Null
    );
    assert_eq!(
        resolve(json!({"model":"m-two","service_tier":"rapid"})),
        Value::Null
    );
    provider.model_service_tiers.clear();
    register(&host, provider);
    assert_eq!(resolve(Value::Null), Value::Null);
    assert_eq!(resolve(request.clone()), Value::Null);
    assert!(block_on(api::dispatch(&host, SERVICE, "select_model", request)).is_err());
}
