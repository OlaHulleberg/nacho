use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::model_catalog::{
    CatalogLookupReq, CatalogLookupRes, CatalogProviderRef, CatalogRefreshReq, CatalogRefreshRes,
};
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvPutReq};
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, HostFuture, decode, encode};
use crate::manifest::SERVICE;

#[derive(Default)]
struct FakeHost {
    store: Mutex<BTreeMap<(String, String), Value>>,
    http_body: Mutex<Option<String>>,
    http_calls: Mutex<usize>,
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => {
                let req: KvGetReq = decode(input)?;
                let val = self
                    .store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&(req.namespace, req.key))
                    .cloned();
                Ok(json!({ "value": val }))
            }
            (services::STORAGE, "kv_put") => {
                let req: KvPutReq = decode(input)?;
                self.store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert((req.namespace, req.key), req.value);
                Ok(Value::Null)
            }
            (services::HTTP, "request") => {
                *self.http_calls.lock().unwrap_or_else(|e| e.into_inner()) += 1;
                let body = self
                    .http_body
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                match body {
                    Some(body) => Ok(json!({ "status": 200, "headers": {}, "body": body })),
                    None => Err(HostError::new("http", "offline")),
                }
            }
            _ => Err(HostError::new("unknown", "unknown call")),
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
        let out = self.handle(service, method, input);
        Box::pin(async move { out })
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut ctx = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(val) = future.as_mut().poll(&mut ctx) {
            return val;
        }
    }
}

fn sample_catalog_json() -> String {
    json!({
        "alibaba-token-plan": {
            "api": "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1",
            "models": {
                "deepseek-v4.1-flash-1017": {
                    "attachment": true,
                    "reasoning": true,
                    "modalities": { "input": ["text", "image"], "output": ["text"] }
                },
                "qwen3.7-max": {
                    "attachment": false,
                    "reasoning": true,
                    "modalities": { "input": ["text"], "output": ["text"] },
                    "limit": { "context": 262144, "output": 32768 },
                    "cost": { "input": 1.2, "output": 4.8, "cache_read": 0.3, "cache_write": 1.5 }
                }
            }
        }
    })
    .to_string()
}

#[allow(clippy::expect_used)]
fn lookup_caps(host: &FakeHost, provider_id: &str, model: &str) -> CatalogLookupRes {
    let req = CatalogLookupReq {
        provider_id: provider_id.to_owned(),
        model: model.to_owned(),
        base_url: None,
    };
    let val = block_on(api::dispatch(
        host,
        SERVICE,
        "lookup",
        encode(&req).expect("encode"),
    ))
    .expect("lookup");
    serde_json::from_value(val).expect("decode lookup")
}

#[test]
fn refresh_caches_and_lookup_resolves_vision_and_reasoning() {
    let host = FakeHost::default();
    *host.http_body.lock().expect("body") = Some(sample_catalog_json());

    let refreshed: CatalogRefreshRes = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            SERVICE,
            "refresh",
            encode(&CatalogRefreshReq {
                providers: vec![CatalogProviderRef {
                    id: "alibaba-token-plan".to_owned(),
                    base_url: "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1"
                        .to_owned(),
                }],
                force: false,
            })
            .expect("encode"),
        ))
        .expect("refresh"),
    )
    .expect("decode refresh");
    assert!(refreshed.fetched);
    assert_eq!(refreshed.provider_count, 1);

    let flash = lookup_caps(&host, "alibaba-token-plan", "deepseek-v4.1-flash-1017");
    assert_eq!(flash.capabilities.as_ref().and_then(|c| c.vision), Some(true));
    assert_eq!(
        flash.capabilities.as_ref().and_then(|c| c.reasoning),
        Some(true)
    );

    let qwen_max = lookup_caps(&host, "alibaba-token-plan", "qwen3.7-max");
    assert_eq!(
        qwen_max.capabilities.as_ref().and_then(|c| c.vision),
        Some(false)
    );
    assert_eq!(*host.http_calls.lock().expect("calls"), 1);
}

#[allow(clippy::expect_used)]
fn alibaba_refresh(force: bool) -> Value {
    encode(&CatalogRefreshReq {
        providers: vec![CatalogProviderRef {
            id: "alibaba-token-plan".to_owned(),
            base_url: "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1"
                .to_owned(),
        }],
        force,
    })
    .expect("encode")
}

#[test]
fn lookup_reports_the_context_window_when_the_catalog_has_one() {
    let host = FakeHost::default();
    *host.http_body.lock().expect("body") = Some(sample_catalog_json());
    block_on(api::dispatch(
        &host,
        SERVICE,
        "refresh",
        alibaba_refresh(false),
    ))
    .expect("refresh");

    let qwen_max = lookup_caps(&host, "alibaba-token-plan", "qwen3.7-max");
    assert_eq!(
        qwen_max
            .capabilities
            .as_ref()
            .and_then(|c| c.context_window),
        Some(262_144)
    );
    let pricing = qwen_max
        .capabilities
        .as_ref()
        .and_then(|c| c.pricing.as_ref())
        .expect("pricing");
    assert!((pricing.input_per_m - 1.2).abs() < 0.001);
    assert!((pricing.output_per_m - 4.8).abs() < 0.001);
    assert_eq!(pricing.cache_read_per_m, Some(0.3));
    assert_eq!(pricing.cache_write_per_m, Some(1.5));
    let flash = lookup_caps(&host, "alibaba-token-plan", "deepseek-v4.1-flash-1017");
    assert_eq!(
        flash.capabilities.as_ref().and_then(|c| c.context_window),
        None
    );
}

#[test]
fn a_cache_from_before_context_windows_is_refetched() {
    let host = FakeHost::default();
    host.store.lock().expect("store").insert(
        ("catalog_models_dev".to_owned(), "capabilities".to_owned()),
        json!({
            "fetched": true,
            "providers": {
                "alibaba-token-plan": { "qwen3.7-max": { "vision": false, "reasoning": true } }
            }
        }),
    );
    *host.http_body.lock().expect("body") = Some(sample_catalog_json());

    block_on(api::dispatch(
        &host,
        SERVICE,
        "refresh",
        alibaba_refresh(false),
    ))
    .expect("refresh");

    assert_eq!(*host.http_calls.lock().expect("calls"), 1);
    let qwen_max = lookup_caps(&host, "alibaba-token-plan", "qwen3.7-max");
    assert_eq!(
        qwen_max
            .capabilities
            .as_ref()
            .and_then(|c| c.context_window),
        Some(262_144)
    );
    let pricing = qwen_max
        .capabilities
        .as_ref()
        .and_then(|c| c.pricing.as_ref())
        .expect("pricing");
    assert!((pricing.input_per_m - 1.2).abs() < 0.001);
    assert!((pricing.output_per_m - 4.8).abs() < 0.001);
    assert_eq!(pricing.cache_read_per_m, Some(0.3));
    assert_eq!(pricing.cache_write_per_m, Some(1.5));

    block_on(api::dispatch(
        &host,
        SERVICE,
        "refresh",
        alibaba_refresh(false),
    ))
    .expect("refresh");
    assert_eq!(*host.http_calls.lock().expect("calls"), 1);
}

#[test]
fn an_old_cache_is_still_used_when_the_catalog_cannot_be_fetched() {
    let host = FakeHost::default();
    host.store.lock().expect("store").insert(
        ("catalog_models_dev".to_owned(), "capabilities".to_owned()),
        json!({
            "fetched": true,
            "providers": {
                "alibaba-token-plan": { "qwen3.7-max": { "vision": false, "reasoning": true } }
            }
        }),
    );

    block_on(api::dispatch(
        &host,
        SERVICE,
        "refresh",
        alibaba_refresh(false),
    ))
    .expect("refresh");

    let qwen_max = lookup_caps(&host, "alibaba-token-plan", "qwen3.7-max");
    let caps = qwen_max.capabilities.expect("capabilities");
    assert_eq!(caps.vision, Some(false));
    assert_eq!(caps.reasoning, Some(true));
    assert_eq!(caps.context_window, None);
}

#[test]
fn a_zero_context_limit_is_not_a_window() {
    let host = FakeHost::default();
    *host.http_body.lock().expect("body") = Some(
        json!({
            "alibaba-token-plan": {
                "api": "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1",
                "models": { "zero-limit": { "limit": { "context": 0 } } }
            }
        })
        .to_string(),
    );
    block_on(api::dispatch(
        &host,
        SERVICE,
        "refresh",
        alibaba_refresh(false),
    ))
    .expect("refresh");
    let found = lookup_caps(&host, "alibaba-token-plan", "zero-limit");
    assert_eq!(
        found.capabilities.as_ref().and_then(|c| c.context_window),
        None
    );
}
