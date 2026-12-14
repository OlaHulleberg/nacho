use std::collections::BTreeMap;

use nacho_contracts::model_catalog::{
    CatalogLookupBatchReq, CatalogLookupBatchRes, CatalogLookupReq, CatalogLookupRes,
    CatalogProviderRef, CatalogRefreshReq, CatalogRefreshRes,
};
use nacho_contracts::services;
use nacho_contracts::timer::{CancelOwnerTimersReq, ScheduleTimerReq};
use nacho_contracts::topics;
use serde_json::{Value, json};

use crate::catalog;
use crate::host::{Host, HostError, call_void, decode, encode};
use crate::manifest::{ID, REFRESH_TOPIC, SERVICE};

const DEFER_REFRESH_DELAY_MS: u64 = 10;

pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    host.cache().invalidate();
    let _ = call_void(
        host,
        services::TIMER,
        "cancel_owner",
        &CancelOwnerTimersReq {
            owner_plugin_id: ID.to_owned(),
        },
    )
    .await;
    Ok(())
}

pub(crate) async fn handle_event<H: Host>(
    host: &H,
    topic: &str,
    payload: Value,
) -> Result<(), HostError> {
    if topic != REFRESH_TOPIC {
        return Ok(());
    }
    let mut request = decode_refresh_req(payload)?;
    request.defer = false;
    let (_, updated) = catalog::refresh(host, &request.providers, request.force).await;
    if updated {
        let _ = host
            .emit(topics::UI_UPDATED, json!({ "origin": ID }))
            .await;
    }
    Ok(())
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != SERVICE {
        return Err(unknown(service, method));
    }
    match method {
        "lookup" => encode(&lookup(host, decode(input)?).await),
        "lookup_batch" => encode(&lookup_batch(host, decode(input)?).await),
        "refresh" => encode(&refresh(host, decode_refresh_req(input)?).await?),
        _ => Err(unknown(service, method)),
    }
}

fn decode_refresh_req(input: Value) -> Result<CatalogRefreshReq, HostError> {
    if input.is_null() {
        Ok(CatalogRefreshReq::default())
    } else {
        decode(input)
    }
}

async fn lookup<H: Host>(host: &H, request: CatalogLookupReq) -> CatalogLookupRes {
    let mut stored = catalog::load_cached(host).await;
    if !stored.fetched || stored.schema != catalog::SCHEMA {
        let single = [CatalogProviderRef {
            id: request.provider_id.clone(),
            base_url: request.base_url.clone().unwrap_or_default(),
        }];
        let (refreshed, _) = catalog::refresh(host, &single, false).await;
        stored = refreshed;
    }
    CatalogLookupRes {
        capabilities: catalog::lookup(&stored, &request.provider_id, &request.model),
    }
}

async fn lookup_batch<H: Host>(
    host: &H,
    request: CatalogLookupBatchReq,
) -> CatalogLookupBatchRes {
    if request.queries.is_empty() {
        return CatalogLookupBatchRes::default();
    }
    let mut stored = catalog::load_cached(host).await;
    if !stored.fetched || stored.schema != catalog::SCHEMA {
        let providers = unique_provider_refs(&request.queries);
        let (refreshed, _) = catalog::refresh(host, &providers, false).await;
        stored = refreshed;
    }
    let items = request
        .queries
        .iter()
        .map(|query| CatalogLookupRes {
            capabilities: catalog::lookup(&stored, &query.provider_id, &query.model),
        })
        .collect();
    CatalogLookupBatchRes { items }
}

fn unique_provider_refs(queries: &[CatalogLookupReq]) -> Vec<CatalogProviderRef> {
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    for query in queries {
        let entry = map.entry(query.provider_id.clone()).or_default();
        if entry.is_empty()
            && let Some(url) = query.base_url.as_deref().filter(|url| !url.trim().is_empty())
        {
            *entry = url.to_owned();
        }
    }
    map.into_iter()
        .map(|(id, base_url)| CatalogProviderRef { id, base_url })
        .collect()
}

async fn refresh<H: Host>(
    host: &H,
    request: CatalogRefreshReq,
) -> Result<CatalogRefreshRes, HostError> {
    if request.defer {
        return schedule_deferred_refresh(host, request).await;
    }
    let (stored, _) = catalog::refresh(host, &request.providers, request.force).await;
    Ok(CatalogRefreshRes {
        fetched: stored.fetched,
        provider_count: stored.providers.len(),
        scheduled: false,
    })
}

async fn schedule_deferred_refresh<H: Host>(
    host: &H,
    mut request: CatalogRefreshReq,
) -> Result<CatalogRefreshRes, HostError> {
    request.defer = false;
    let timer_req = ScheduleTimerReq {
        timer_id: Some(REFRESH_TOPIC.to_owned()),
        delay_ms: DEFER_REFRESH_DELAY_MS,
        topic: REFRESH_TOPIC.to_owned(),
        payload: encode(&request)?,
        owner_plugin_id: ID.to_owned(),
    };
    let scheduled = call_void(host, services::TIMER, "schedule", &timer_req)
        .await
        .is_ok();
    Ok(CatalogRefreshRes {
        fetched: false,
        provider_count: 0,
        scheduled,
    })
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}
