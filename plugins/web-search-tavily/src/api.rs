use nacho_contracts::web_search::{INFO_METHOD, SEARCH_METHOD, WebSearchProviderInfo, WebSearchReq};
use serde_json::Value;

use crate::host::{Host, HostError, decode, encode};
use crate::manifest::SERVICE;
use crate::search;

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
        INFO_METHOD => encode(&info()),
        SEARCH_METHOD => encode(&search::search(host, decode::<WebSearchReq>(input)?).await?),
        _ => Err(unknown(service, method)),
    }
}

fn info() -> WebSearchProviderInfo {
    WebSearchProviderInfo {
        id: "tavily".to_owned(),
        label: "Tavily".to_owned(),
        description: "Web search through the Tavily Search API.".to_owned(),
        priority: 90,
        available: true,
    }
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}
