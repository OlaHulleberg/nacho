use nacho_contracts::agent::AgentEngineDescriptor;
use nacho_contracts::llm::{ModelConfig, ReasoningEffort};
use nacho_contracts::providers::{KeySource, ProviderPreset, ProviderStateRes, ResolveModelRes};
use nacho_contracts::services;
use serde_json::Value;

use crate::host::{Host, call_json};
use crate::state;

pub(crate) struct ProvidersView {
    pub state: ProviderStateRes,
    pub selected: Option<ProviderPreset>,
    pub pinned: Vec<String>,
    pub engine: Option<AgentEngineDescriptor>,
}

pub(crate) struct Resolved {
    pub config: ModelConfig,
    pub supports_vision: bool,
    pub context_window: Option<u32>,
    pub ready: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct ModelChoice {
    pub provider_id: String,
    pub provider_service: String,
    pub provider_label: String,
    pub provider_icon: Option<String>,
    pub model: String,
    pub model_label: String,
    pub tags: Vec<String>,
}

pub(crate) fn fallback() -> ProviderStateRes {
    ProviderStateRes {
        providers: Vec::new(),
        active_provider_id: String::new(),
        active_model: String::new(),
        active_account_id: None,
        active_reasoning_effort: None,
        active_reasoning_levels: Vec::new(),
        active_permission_mode: Default::default(),
        active_permission_modes: Vec::new(),
        active_supports_vision: false,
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
    let pinned = state::load_pinned_models(host).await;
    let engine = call_json::<_, _, AgentEngineDescriptor>(
        host,
        services::LOOP,
        "describe",
        &Value::Null,
    )
    .await
    .ok();
    ProvidersView {
        state,
        selected,
        pinned,
        engine,
    }
}

pub(crate) fn is_pinned(pinned: &[String], provider_id: &str, model: &str) -> bool {
    let key = state::model_pin_key(provider_id, model);
    pinned.iter().any(|item| item == &key)
}

pub(crate) fn split_model_display(model: &str) -> (&str, Option<&str>) {
    match model.split_once('/') {
        Some((vendor, name)) if !vendor.is_empty() && !name.is_empty() => (name, Some(vendor)),
        _ => (model, None),
    }
}

fn pick(state: &ProviderStateRes, selected_id: &str) -> Option<ProviderPreset> {
    if selected_id.is_empty() || selected_id == state::NONE_SELECTED {
        return None;
    }
    state
        .providers
        .iter()
        .find(|provider| provider.id == selected_id)
        .cloned()
}

pub(crate) fn ready(provider: &ProviderPreset) -> bool {
    provider.key_source != KeySource::Missing
}

pub(crate) fn reasoning_label(effort: Option<ReasoningEffort>) -> &'static str {
    match effort {
        None => "Auto",
        Some(ReasoningEffort::Off) => "Off",
        Some(ReasoningEffort::Low) => "Low",
        Some(ReasoningEffort::Medium) => "Medium",
        Some(ReasoningEffort::High) => "High",
        Some(ReasoningEffort::Extra) => "Extra",
    }
}

pub(crate) fn active_model_display(state: &ProviderStateRes) -> String {
    if state.active_model.is_empty() {
        return String::new();
    }
    if let Some(label) = state
        .providers
        .iter()
        .find(|p| p.id == state.active_provider_id)
        .and_then(|p| p.model_labels.get(&state.active_model))
    {
        return label.clone();
    }
    split_model_display(&state.active_model).0.to_owned()
}

pub(crate) fn model_label(state: &ProviderStateRes) -> String {
    if state.ready && !state.active_model.is_empty() {
        let base = active_model_display(state);
        match state.active_reasoning_effort {
            Some(effort) => format!("{base} {}", reasoning_label(Some(effort))),
            None => base,
        }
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

fn capability_tags(
    provider: &ProviderPreset,
    model: &str,
    state: &ProviderStateRes,
) -> Vec<String> {
    let active = provider.id == state.active_provider_id && model == state.active_model;
    let vision = provider
        .model_vision
        .get(model)
        .copied()
        .unwrap_or(active && state.active_supports_vision);
    let levels = provider
        .model_reasoning_levels
        .get(model)
        .map(Vec::as_slice)
        .unwrap_or(if active {
            &state.active_reasoning_levels
        } else {
            &[]
        });
    let mut tags = Vec::new();
    if vision {
        tags.push("Vision".to_owned());
    }
    if levels.iter().any(|level| *level != ReasoningEffort::Off) {
        tags.push("Reasoning".to_owned());
    }
    tags
}

pub(crate) fn choices(state: &ProviderStateRes) -> Vec<ModelChoice> {
    let mut seen: std::collections::HashSet<(&str, &str)> = std::collections::HashSet::new();
    let mut engine_choices: Vec<ModelChoice> = Vec::new();
    let mut harness_choices: Vec<ModelChoice> = Vec::new();
    for provider in state.providers.iter().filter(|provider| ready(provider)) {
        let target = if provider.service == services::ACP_REMOTE {
            &mut harness_choices
        } else {
            &mut engine_choices
        };
        for model in &provider.models {
            if seen.insert((provider.id.as_str(), model.as_str())) {
                let model_label = provider
                    .model_labels
                    .get(model)
                    .filter(|label| !label.trim().is_empty())
                    .cloned()
                    .unwrap_or_else(|| split_model_display(model).0.to_owned());
                target.push(ModelChoice {
                    provider_id: provider.id.clone(),
                    provider_service: provider.service.clone(),
                    provider_label: provider.label.clone(),
                    provider_icon: provider.icon.clone(),
                    model: model.clone(),
                    model_label,
                    tags: capability_tags(provider, model, state),
                });
            }
        }
    }
    engine_choices.extend(harness_choices);
    engine_choices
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
            supports_vision: response.supports_vision,
            context_window: response.context_window,
            ready: response.ready,
        };
    }
    fallback_resolve(host).await
}

async fn fallback_resolve<H: Host>(host: &H) -> Resolved {
    let state = get_state(host).await;
    let Some(provider) = state
        .providers
        .iter()
        .find(|provider| provider.id == state.active_provider_id)
        .or_else(|| state.providers.iter().find(|provider| ready(provider)))
        .cloned()
    else {
        return not_ready();
    };
    let model = active_model(&state, &provider);
    let base_url = provider.base_url_override.clone();
    let ready = ready(&provider) && !model.is_empty();
    Resolved {
        config: ModelConfig {
            provider: provider.protocol,
            model,
            base_url,
            api_key: None,
            max_tokens: None,
            reasoning_effort: state.active_reasoning_effort,
            account_id: state.active_account_id,
            permission_mode: None,
        },
        supports_vision: state.active_supports_vision,
        context_window: None,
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
            reasoning_effort: None,
            account_id: None,
            permission_mode: None,
        },
        supports_vision: false,
        context_window: None,
        ready: false,
    }
}