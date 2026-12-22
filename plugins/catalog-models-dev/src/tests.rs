use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;

use nacho_contracts::model_catalog::{
    CatalogLookupBatchReq, CatalogLookupBatchRes, CatalogLookupReq, CatalogLookupRes,
    CatalogProviderRef, CatalogRefreshReq, CatalogRefreshRes,
};
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvPutReq};
use nacho_contracts::timer::{CancelOwnerTimersReq, ScheduleTimerReq};
use nacho_contracts::topics;
use serde_json::{Value, json};

use crate::api;
use crate::catalog::CatalogCache;
use crate::host::{Host, HostError, HostFuture, decode, encode};
use crate::manifest::{ID, REFRESH_TOPIC, SERVICE};

struct FakeHost {
    store: Mutex<BTreeMap<(String, String), Value>>,
    http_body: Mutex<Option<String>>,
    http_calls: Mutex<usize>,
    kv_get_calls: Mutex<usize>,
    timer_enabled: Mutex<bool>,
    scheduled_timers: Mutex<Vec<ScheduleTimerReq>>,
    cancelled_owners: Mutex<Vec<String>>,
    emitted: Mutex<Vec<String>>,
    cache: CatalogCache,
}

impl Default for FakeHost {
    fn default() -> Self {
        Self {
            store: Mutex::new(BTreeMap::new()),
            http_body: Mutex::new(None),
            http_calls: Mutex::new(0),
            kv_get_calls: Mutex::new(0),
            timer_enabled: Mutex::new(true),
            scheduled_timers: Mutex::new(Vec::new()),
            cancelled_owners: Mutex::new(Vec::new()),
            emitted: Mutex::new(Vec::new()),
            cache: CatalogCache::default(),
        }
    }
}

impl FakeHost {
    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => {
                *self.kv_get_calls.lock().unwrap_or_else(|e| e.into_inner()) += 1;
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
            (services::TIMER, "schedule") => self.schedule_timer(input),
            (services::TIMER, "cancel_owner") => self.cancel_owner(input),
            _ => Err(HostError::new("unknown", "unknown call")),
        }
    }

    fn schedule_timer(&self, input: Value) -> Result<Value, HostError> {
        if !*self.timer_enabled.lock().unwrap_or_else(|e| e.into_inner()) {
            return Err(HostError::new("service_not_found", "timer unavailable"));
        }
        let req: ScheduleTimerReq = decode(input)?;
        let timer_id = req.timer_id.clone().unwrap_or_else(|| "t-1".to_owned());
        let delay_ms = req.delay_ms;
        self.scheduled_timers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(req);
        Ok(json!({ "timer_id": timer_id, "delay_ms": delay_ms }))
    }

    fn cancel_owner(&self, input: Value) -> Result<Value, HostError> {
        let req: CancelOwnerTimersReq = decode(input)?;
        self.cancelled_owners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(req.owner_plugin_id);
        Ok(json!({ "cancelled": 1 }))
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

    fn emit<'a>(&'a self, topic: &'a str, _data: Value) -> HostFuture<'a, Result<(), HostError>> {
        self.emitted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(topic.to_owned());
        Box::pin(async { Ok(()) })
    }

    fn cache(&self) -> &CatalogCache {
        &self.cache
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
                    "modalities": { "input": ["text", "image", "audio"], "output": ["text"] }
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
                defer: false,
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
    assert_eq!(flash.capabilities.as_ref().and_then(|c| c.supports_audio), Some(true));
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
        defer: false,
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

#[allow(clippy::expect_used)]
fn lookup_batch(host: &FakeHost, queries: Vec<CatalogLookupReq>) -> CatalogLookupBatchRes {
    let val = block_on(api::dispatch(
        host,
        SERVICE,
        "lookup_batch",
        encode(&CatalogLookupBatchReq { queries }).expect("encode"),
    ))
    .expect("lookup_batch");
    serde_json::from_value(val).expect("decode lookup_batch")
}

#[test]
fn in_memory_cache_avoids_repeated_sqlite_reads() {
    let host = FakeHost::default();
    *host.http_body.lock().expect("body") = Some(sample_catalog_json());
    block_on(api::dispatch(
        &host,
        SERVICE,
        "refresh",
        alibaba_refresh(false),
    ))
    .expect("refresh");
    assert_eq!(*host.kv_get_calls.lock().expect("kv_get_calls"), 1);

    for _ in 0..5 {
        let caps = lookup_caps(&host, "alibaba-token-plan", "qwen3.7-max");
        assert_eq!(
            caps.capabilities.as_ref().and_then(|c| c.context_window),
            Some(262_144)
        );
    }
    let batch = lookup_batch(
        &host,
        vec![
            CatalogLookupReq {
                provider_id: "alibaba-token-plan".to_owned(),
                model: "qwen3.7-max".to_owned(),
                base_url: None,
            },
            CatalogLookupReq {
                provider_id: "alibaba-token-plan".to_owned(),
                model: "deepseek-v4.1-flash-1017".to_owned(),
                base_url: None,
            },
        ],
    );
    assert_eq!(batch.items.len(), 2);
    assert_eq!(*host.kv_get_calls.lock().expect("kv_get_calls"), 1);
}

#[test]
fn refresh_and_unmount_invalidate_in_memory_cache() {
    let host = FakeHost::default();
    *host.http_body.lock().expect("body") = Some(sample_catalog_json());
    block_on(api::dispatch(
        &host,
        SERVICE,
        "refresh",
        alibaba_refresh(false),
    ))
    .expect("refresh v1");
    assert_eq!(
        lookup_caps(&host, "alibaba-token-plan", "qwen3.7-max")
            .capabilities
            .and_then(|c| c.vision),
        Some(false)
    );

    *host.http_body.lock().expect("body") = Some(
        json!({
            "alibaba-token-plan": {
                "models": {
                    "qwen3.7-max": {
                        "attachment": true,
                        "reasoning": true,
                        "modalities": { "input": ["text", "image"] },
                        "limit": { "context": 524288 }
                    }
                }
            }
        })
        .to_string(),
    );
    block_on(api::dispatch(
        &host,
        SERVICE,
        "refresh",
        alibaba_refresh(true),
    ))
    .expect("refresh v2");
    let updated = lookup_caps(&host, "alibaba-token-plan", "qwen3.7-max")
        .capabilities
        .expect("v2 caps");
    assert_eq!(updated.vision, Some(true));
    assert_eq!(updated.context_window, Some(524_288));

    let reads_before_unmount = *host.kv_get_calls.lock().expect("reads");
    block_on(api::unmount(&host)).expect("unmount");
    assert_eq!(*host.cancelled_owners.lock().expect("cancelled"), vec![ID]);
    let _ = lookup_caps(&host, "alibaba-token-plan", "qwen3.7-max");
    assert_eq!(
        *host.kv_get_calls.lock().expect("reads"),
        reads_before_unmount + 1
    );
}

#[test]
fn lookup_batch_preserves_order_and_resolves_all_entries_in_one_pass() {
    let host = FakeHost::default();
    *host.http_body.lock().expect("body") = Some(sample_catalog_json());
    block_on(api::dispatch(
        &host,
        SERVICE,
        "refresh",
        alibaba_refresh(false),
    ))
    .expect("refresh");
    host.cache.invalidate();
    *host.kv_get_calls.lock().expect("reads") = 0;

    let res = lookup_batch(
        &host,
        vec![
            CatalogLookupReq {
                provider_id: "alibaba-token-plan".to_owned(),
                model: "missing-model".to_owned(),
                base_url: None,
            },
            CatalogLookupReq {
                provider_id: "alibaba-token-plan".to_owned(),
                model: "QWEN3.7-MAX".to_owned(),
                base_url: None,
            },
            CatalogLookupReq {
                provider_id: "alibaba-token-plan".to_owned(),
                model: "vendor/deepseek-v4.1-flash-1017".to_owned(),
                base_url: None,
            },
        ],
    );
    assert_eq!(*host.kv_get_calls.lock().expect("reads"), 1);
    assert_eq!(res.items.len(), 3);
    assert!(res.items[0].capabilities.is_none());
    assert_eq!(
        res.items[1]
            .capabilities
            .as_ref()
            .and_then(|c| c.context_window),
        Some(262_144)
    );
    assert_eq!(
        res.items[2].capabilities.as_ref().and_then(|c| c.vision),
        Some(true)
    );
}

#[test]
fn deferred_refresh_schedules_timer_without_blocking_on_http() {
    let host = FakeHost::default();
    *host.http_body.lock().expect("body") = Some(sample_catalog_json());

    let deferred_res: CatalogRefreshRes = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            SERVICE,
            "refresh",
            json!({
                "providers": [{ "id": "alibaba-token-plan", "base_url": "" }],
                "force": true,
                "defer": true
            }),
        ))
        .expect("deferred refresh"),
    )
    .expect("decode deferred");
    assert!(deferred_res.scheduled);
    assert!(!deferred_res.fetched);
    assert_eq!(*host.http_calls.lock().expect("http_calls"), 0);

    let scheduled = host.scheduled_timers.lock().expect("timers").clone();
    assert_eq!(scheduled.len(), 1);
    assert_eq!(scheduled[0].timer_id.as_deref(), Some(REFRESH_TOPIC));
    assert_eq!(scheduled[0].delay_ms, 10);
    assert_eq!(scheduled[0].topic, REFRESH_TOPIC);
    assert_eq!(scheduled[0].owner_plugin_id, ID);
    assert_eq!(scheduled[0].payload["defer"], json!(false));

    block_on(api::handle_event(
        &host,
        &scheduled[0].topic,
        scheduled[0].payload.clone(),
    ))
    .expect("timer event");
    assert_eq!(*host.http_calls.lock().expect("http_calls"), 1);
    assert_eq!(
        *host.emitted.lock().expect("emitted"),
        vec![topics::UI_UPDATED.to_owned()]
    );
    assert_eq!(
        lookup_caps(&host, "alibaba-token-plan", "qwen3.7-max")
            .capabilities
            .and_then(|c| c.context_window),
        Some(262_144)
    );
    assert_eq!(
        lookup_caps(&host, "acp_opencode", "alibaba-token-plan/qwen3.7-max")
            .capabilities
            .and_then(|c| c.context_window),
        Some(262_144)
    );
    assert_eq!(
        lookup_caps(&host, "acp_vibe", "qwen3.7-max")
            .capabilities
            .and_then(|c| c.context_window),
        Some(262_144)
    );
}

#[test]
fn deferred_refresh_degrades_cleanly_when_timer_service_is_absent() {
    let host = FakeHost::default();
    *host.timer_enabled.lock().expect("timer") = false;
    *host.http_body.lock().expect("body") = Some(sample_catalog_json());

    let res: CatalogRefreshRes = serde_json::from_value(
        block_on(api::dispatch(
            &host,
            SERVICE,
            "refresh",
            json!({
                "providers": [{ "id": "alibaba-token-plan", "base_url": "" }],
                "force": true,
                "background": true
            }),
        ))
        .expect("background refresh without timer"),
    )
    .expect("decode");
    assert!(!res.scheduled);
    assert!(!res.fetched);
    assert_eq!(*host.http_calls.lock().expect("http_calls"), 0);
}
