use nacho_contracts::services;
use nacho_contracts::web_search::{
    INFO_METHOD, SEARCH_METHOD, WebSearchProviderInfo, WebSearchProviderRes, WebSearchReq,
    WebSearchRes,
};
use serde_json::Value;

use crate::host::{Host, HostError, call_json};

const DEFAULT_LIMIT: u8 = 5;
const MAX_LIMIT: u8 = 10;

struct Candidate {
    service: String,
    info: WebSearchProviderInfo,
}

pub(crate) async fn list<H: Host>(host: &H) -> Vec<WebSearchProviderInfo> {
    candidates(host)
        .await
        .into_iter()
        .map(|candidate| candidate.info)
        .collect()
}

pub(crate) async fn search<H: Host>(
    host: &H,
    request: WebSearchReq,
) -> Result<WebSearchRes, HostError> {
    let query = request.query.trim();
    if query.is_empty() {
        return Err(HostError::new(
            "invalid_arguments",
            "query must not be empty",
        ));
    }
    let limit = request.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let candidates = select_candidates(candidates(host).await, request.provider_id.as_deref())?;
    if candidates.is_empty() {
        return Err(no_providers());
    }
    let provider_request = WebSearchReq {
        query: query.to_owned(),
        provider_id: None,
        limit: Some(limit),
    };
    search_candidates(host, &provider_request, candidates).await
}

async fn search_candidates<H: Host>(
    host: &H,
    request: &WebSearchReq,
    candidates: Vec<Candidate>,
) -> Result<WebSearchRes, HostError> {
    let mut failures = Vec::new();
    for candidate in candidates {
        match call_json::<_, _, WebSearchProviderRes>(
            host,
            &candidate.service,
            SEARCH_METHOD,
            request,
        )
        .await
        {
            Ok(response) => return Ok(success(request, candidate.info, response)),
            Err(error) => failures.push(format!("{}: {}", candidate.info.label, error.message)),
        }
    }
    Err(HostError::new(
        "web_search_failed",
        format!("Web search failed: {}", failures.join("; ")),
    ))
}

fn success(
    request: &WebSearchReq,
    info: WebSearchProviderInfo,
    response: WebSearchProviderRes,
) -> WebSearchRes {
    WebSearchRes {
        query: request.query.clone(),
        provider_id: info.id,
        provider_label: info.label,
        results: response.results,
    }
}

fn select_candidates(
    candidates: Vec<Candidate>,
    provider_id: Option<&str>,
) -> Result<Vec<Candidate>, HostError> {
    let Some(provider_id) = provider_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return Ok(candidates
            .into_iter()
            .filter(|candidate| candidate.info.available)
            .collect());
    };
    let matching: Vec<Candidate> = candidates
        .into_iter()
        .filter(|candidate| candidate.info.id == provider_id)
        .collect();
    if matching.is_empty() {
        return Err(HostError::new(
            "web_search_provider_not_found",
            format!("Web search provider '{provider_id}' is not available"),
        ));
    }
    let available: Vec<Candidate> = matching
        .into_iter()
        .filter(|candidate| candidate.info.available)
        .collect();
    if available.is_empty() {
        return Err(HostError::new(
            "web_search_provider_unavailable",
            format!("Web search provider '{provider_id}' is not configured"),
        ));
    }
    Ok(available)
}

async fn candidates<H: Host>(host: &H) -> Vec<Candidate> {
    let services = active_provider_services(host).await;
    let mut candidates = Vec::new();
    for service in services {
        if let Ok(info) = call_json::<_, _, WebSearchProviderInfo>(
            host,
            &service,
            INFO_METHOD,
            &Value::Null,
        )
        .await
        {
            candidates.push(Candidate { service, info });
        }
    }
    candidates.sort_by(|left, right| {
        right
            .info
            .priority
            .cmp(&left.info.priority)
            .then_with(|| left.info.id.cmp(&right.info.id))
    });
    candidates
}

async fn active_provider_services<H: Host>(host: &H) -> Vec<String> {
    let Ok(status) = host
        .call(services::KERNEL_CONTROL, "status", Value::Null)
        .await
    else {
        return Vec::new();
    };
    let Some(active) = status.get("active_services").and_then(Value::as_array) else {
        return Vec::new();
    };
    active
        .iter()
        .filter_map(Value::as_str)
        .filter(|service| service.starts_with(services::WEB_SEARCH_PROVIDER_PREFIX))
        .map(str::to_owned)
        .collect()
}

fn no_providers() -> HostError {
    HostError::new(
        "web_search_unavailable",
        "No web search providers are active. Enable a web search provider plugin.",
    )
}
