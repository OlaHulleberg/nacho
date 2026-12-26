use nacho_contracts::llm::ModelConfig;
use nacho_contracts::providers::{ProviderStateRes, ResolveModelReq, ResolveModelRes};
use nacho_contracts::services;
use serde_json::Value;

use crate::host::{Host, call_json};

pub(crate) async fn resolve(host: &impl Host, config: &mut ModelConfig) {
    if config.api_key.is_some() || config.provider == "mock" || config.provider.is_empty() {
        return;
    }
    let request = ResolveModelReq {
        provider_id: Some(provider_id(host, config).await),
        model: Some(config.model.clone()),
        account_id: Some(config.effective_account_id().to_owned()),
        reasoning_effort: config.reasoning_effort,
        reasoning_effort_value: config.reasoning_effort_value.clone(),
        service_tier: config.service_tier.clone(),
        permission_mode: config.permission_mode,
    };
    let Ok(resolved) =
        call_json::<_, _, ResolveModelRes>(host, services::PROVIDERS, "resolve_model", &request)
            .await
    else {
        return;
    };
    let active = resolved.config;
    if resolved.ready
        && active.provider == config.provider
        && active.model == config.model
        && active.base_url == config.base_url
        && active.effective_account_id() == config.effective_account_id()
    {
        config.api_key = active.api_key;
    }
}

async fn provider_id(host: &impl Host, config: &ModelConfig) -> String {
    let state =
        call_json::<_, _, ProviderStateRes>(host, services::PROVIDERS, "get_state", &Value::Null)
            .await;
    let Ok(state) = state else {
        return config.provider.clone();
    };
    state
        .providers
        .into_iter()
        .filter(|preset| preset.protocol == config.provider)
        .filter(|preset| {
            let url = preset
                .base_url_override
                .as_ref()
                .unwrap_or(&preset.default_base_url);
            config.base_url.as_ref() == Some(url)
        })
        .max_by_key(|preset| preset.id == state.active_provider_id)
        .map_or_else(|| config.provider.clone(), |preset| preset.id)
}
