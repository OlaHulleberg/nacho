use nacho_contracts::services;
use nacho_contracts::web_search::{ListWebSearchProvidersRes, WebSearchReq};
use serde_json::Value;

use crate::host::{Host, HostError, decode, encode};
use crate::providers;
use crate::tool;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    tool::register(host).await;
    Ok(())
}

pub(crate) async fn unmount<H: Host>(host: &H) {
    tool::unregister(host).await;
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != services::WEB_SEARCH {
        return Err(unknown(service, method));
    }
    match method {
        "search" => encode(&providers::search(host, decode::<WebSearchReq>(input)?).await?),
        "list_providers" => encode(&ListWebSearchProvidersRes {
            providers: providers::list(host).await,
        }),
        "invoke_tool" => encode(&tool::invoke(host, decode(input)?).await?),
        _ => Err(unknown(service, method)),
    }
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}
