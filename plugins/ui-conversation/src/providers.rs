use nacho_contracts::llm::ModelConfig;
use nacho_contracts::providers::{KeySource, ProviderPreset, ProviderStateRes, ResolveModelRes};
use nacho_contracts::services;
use serde_json::Value;

use crate::host::{Host, call_json};

pub(crate) struct ProvidersView {
    pub state: ProviderStateRes,
    pub selected: Option<ProviderPreset>,
}

pub(crate) struct Resolved {
    pub config: ModelConfig,
    pub ready: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct ModelChoice {
    pub provider_id: String,
    pub provider_label: String,
    pub provider_icon: Option<String>,
    pub model: String,
}

pub(crate) fn fallback() -> ProviderStateRes {
    ProviderStateRes {
        providers: Vec::new(),
        active_provider_id: String::new(),
        active_model: String::new(),
        ready: false,
    }
}

pub(crate) async fn get_state<H: Host>(host: &H) -> ProviderStateRes {
    call_json::<_, _, ProviderStateRes>(host, services::PROVIDERS, "get_state", &Value::Null)
        .await
        .unwrap_or_else(|_| fallback())
}

pub(crate) async fn load<H: Host>(host: &H, selected_id: &str) -> ProvidersView {
    let state = get_state(host).await;
    let selected = pick(&state, selected_id);
    ProvidersView { state, selected }
}

pub(crate) async fn load_synced<H: Host>(host: &H, selected_id: &str) -> ProvidersView {
    let initial = load(host, selected_id).await;
    if let Some(target) = initial.selected.as_ref()
        && should_sync(target)
    {
        sync_if_needed(host, &target.id).await;
        return load(host, selected_id).await;
    }
    initial
}

fn should_sync(provider: &ProviderPreset) -> bool {
    provider.models.len() <= 8 && (ready(provider) || provider.id == "openrouter")
}

pub(crate) async fn sync_if_needed<H: Host>(host: &H, provider_id: &str) {
    if provider_id.trim().is_empty() {
        return;
    }
    let _ = host
        .call(
            services::PROVIDERS,
            "sync_models",
            serde_json::json!({ "provider_id": provider_id }),
        )
        .await;
}

pub(crate) fn split_model_display(model: &str) -> (&str, Option<&str>) {
    match model.split_once('/') {
        Some((vendor, name)) if !vendor.is_empty() && !name.is_empty() => (name, Some(vendor)),
        _ => (model, None),
    }
}

fn pick(state: &ProviderStateRes, selected_id: &str) -> Option<ProviderPreset> {
    let wanted = if selected_id.is_empty() {
        state.active_provider_id.as_str()
    } else {
        selected_id
    };
    state
        .providers
        .iter()
        .find(|provider| provider.id == wanted)
        .or_else(|| {
            state
                .providers
                .iter()
                .find(|provider| provider.id == state.active_provider_id)
        })
        .or_else(|| state.providers.first())
        .cloned()
}

pub(crate) fn ready(provider: &ProviderPreset) -> bool {
    provider.key_source != KeySource::Missing
}

pub(crate) fn model_label(state: &ProviderStateRes) -> String {
    if state.ready && !state.active_model.is_empty() {
        split_model_display(&state.active_model).0.to_owned()
    } else {
        "Select model".to_owned()
    }
}

pub(crate) fn active_provider_icon(state: &ProviderStateRes) -> Option<String> {
    if !state.ready {
        return None;
    }
    state
        .providers
        .iter()
        .find(|provider| provider.id == state.active_provider_id)
        .and_then(|provider| provider.icon.clone())
}

pub(crate) fn choices(state: &ProviderStateRes) -> Vec<ModelChoice> {
    let mut choices: Vec<ModelChoice> = Vec::new();
    for provider in state.providers.iter().filter(|provider| ready(provider)) {
        for model in &provider.models {
            let choice = ModelChoice {
                provider_id: provider.id.clone(),
                provider_label: provider.label.clone(),
                provider_icon: provider.icon.clone(),
                model: model.clone(),
            };
            if !choices
                .iter()
                .any(|known| known.provider_id == choice.provider_id && known.model == choice.model)
            {
                choices.push(choice);
            }
        }
    }
    choices
}

pub(crate) async fn resolve<H: Host>(host: &H) -> Resolved {
    if let Ok(response) = call_json::<_, _, ResolveModelRes>(
        host,
        services::PROVIDERS,
        "resolve_model",
        &Value::Null,
    )
    .await
    {
        return Resolved {
            config: response.config,
            ready: response.ready,
        };
    }
    fallback_resolve(host).await
}

async fn fallback_resolve<H: Host>(host: &H) -> Resolved {
    let view = load(host, "").await;
    let Some(provider) = view.selected else {
        return not_ready();
    };
    let model = active_model(&view.state, &provider);
    let base_url = provider.base_url_override.clone();
    let ready = ready(&provider) && !model.is_empty();
    Resolved {
        config: ModelConfig {
            provider: provider.protocol,
            model,
            base_url,
            api_key: None,
            max_tokens: None,
        },
        ready,
    }
}

fn active_model(state: &ProviderStateRes, provider: &ProviderPreset) -> String {
    if !state.active_model.is_empty() {
        state.active_model.clone()
    } else {
        provider.models.first().cloned().unwrap_or_default()
    }
}

fn not_ready() -> Resolved {
    Resolved {
        config: ModelConfig {
            provider: String::new(),
            model: String::new(),
            base_url: None,
            api_key: None,
            max_tokens: None,
        },
        ready: false,
    }
}