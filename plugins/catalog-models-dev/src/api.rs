use nacho_contracts::model_catalog::{
    CatalogLookupReq, CatalogLookupRes, CatalogProviderRef, CatalogRefreshReq, CatalogRefreshRes,
};
use serde_json::Value;

use crate::catalog;
use crate::host::{Host, HostError, decode, encode};
use crate::manifest::SERVICE;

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
        "refresh" => encode(&refresh(host, decode(input)?).await),
        _ => Err(unknown(service, method)),
    }
}

async fn lookup<H: Host>(host: &H, request: CatalogLookupReq) -> CatalogLookupRes {
    let mut stored = catalog::load_cached(host).await;
    if !stored.fetched || stored.schema != catalog::SCHEMA {
        let single = [CatalogProviderRef {
            id: request.provider_id.clone(),
            base_url: request.base_url.clone().unwrap_or_default(),
        }];
        stored = catalog::refresh(host, &single, false).await;
    }
    CatalogLookupRes {
        capabilities: catalog::lookup(&stored, &request.provider_id, &request.model),
    }
}

async fn refresh<H: Host>(host: &H, request: CatalogRefreshReq) -> CatalogRefreshRes {
    let stored = catalog::refresh(host, &request.providers, request.force).await;
    CatalogRefreshRes {
        fetched: stored.fetched,
        provider_count: stored.providers.len(),
    }
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}
