use nacho_contracts::agent::AgentEngineDescriptor;
use nacho_contracts::llm::{ModelConfig, ReasoningEffort, ReasoningOption};
use nacho_contracts::orchestration::{ListTaskViewsReq, ListTaskViewsRes};
use nacho_contracts::providers::{KeySource, ProviderPreset, ProviderStateRes, ResolveModelRes};
use nacho_contracts::services;
use nacho_contracts::session::{CheckpointGetReq, CheckpointGetRes};
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::state;

pub(crate) struct ProvidersView {
    pub voice: nacho_contracts::voice::VoiceStatus,
    pub state: ProviderStateRes,
    pub session_id: Option<String>,
    pub pinned: Vec<String>,
    pub engine: Option<AgentEngineDescriptor>,
}

pub(crate) struct Resolved {
    pub config: ModelConfig,
    pub supports_audio: Option<bool>,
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
        active_reasoning_effort_value: None,
        active_reasoning_levels: Vec::new(),
        active_reasoning_options: Vec::new(),
        active_permission_mode: Default::default(),
        active_permission_modes: Vec::new(),
        active_supports_audio: Some(false),
        active_supports_vision: false,
        ready: false,
    }
}

pub(crate) async fn get_state<H: Host>(host: &H) -> ProviderStateRes {
    call_json::<_, _, ProviderStateRes>(host, services::PROVIDERS, "get_state", &Value::Null)
        .await
        .unwrap_or_else(|_| fallback())
}

const THREAD_MODEL: &str = "thread_model";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct ThreadModel {
    pub provider_id: String,
    pub model: String,
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort_value: Option<String>,
}

pub(crate) async fn load_thread_model<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<Option<ThreadModel>, HostError> {
    let request = KvGetReq {
        namespace: THREAD_MODEL.into(),
        key: session_id.into(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    response.value.map(decode).transpose()
}

pub(crate) async fn save_thread_model<H: Host>(
    host: &H,
    session_id: &str,
    model: &ThreadModel,
) -> Result<(), HostError> {
    let request = KvPutReq {
        namespace: THREAD_MODEL.into(),
        key: session_id.into(),
        value: encode(model)?,
    };
    call_void(host, services::STORAGE, "kv_put", &request).await
}

pub(crate) async fn thread_state<H: Host>(
    host: &H,
    session_id: Option<&str>,
) -> Result<ProviderStateRes, HostError> {
    let mut state = get_state(host).await;
    if let Some(id) = session_id
        && let Some(choice) = resolve_session_model(host, id).await?
    {
        overlay_model(host, &mut state, choice).await;
    }
    Ok(state)
}

async fn resolve_session_model<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<Option<ThreadModel>, HostError> {
    if let Some(choice) = load_thread_model(host, session_id).await? {
        return Ok(Some(choice));
    }
    if let Some(choice) = load_subagent_model(host, session_id).await {
        return Ok(Some(choice));
    }
    Ok(load_checkpoint_model(host, session_id).await)
}

async fn load_subagent_model<H: Host>(host: &H, session_id: &str) -> Option<ThreadModel> {
    let res: ListTaskViewsRes = call_json(
        host,
        services::ORCHESTRATION,
        "list_task_views",
        &ListTaskViewsReq::default(),
    )
    .await
    .ok()?;
    let task = res
        .tasks
        .into_iter()
        .filter(|task| task.child_session_id == session_id)
        .max_by_key(|task| task.revision)?;
    let provider_id = task.provider_id.filter(|id| !id.trim().is_empty())?;
    let model = task.model.filter(|m| !m.trim().is_empty())?;
    Some(ThreadModel {
        provider_id,
        model,
        reasoning_effort: task.reasoning_effort,
        reasoning_effort_value: None,
    })
}

async fn load_checkpoint_model<H: Host>(host: &H, session_id: &str) -> Option<ThreadModel> {
    let req = CheckpointGetReq {
        session_id: session_id.to_owned(),
    };
    let res: CheckpointGetRes = call_json(host, services::SESSION, "get_checkpoint", &req)
        .await
        .ok()?;
    let cfg = res.checkpoint?.get("model_config")?.clone();
    let model_cfg: ModelConfig = serde_json::from_value(cfg).ok()?;
    let provider_id = model_cfg.provider.trim().to_owned();
    let model = model_cfg.model.trim().to_owned();
    if provider_id.is_empty() || model.is_empty() {
        return None;
    }
    Some(ThreadModel {
        provider_id,
        model,
        reasoning_effort: model_cfg.reasoning_effort,
        reasoning_effort_value: model_cfg.reasoning_effort_value,
    })
}

fn selected_option_value(
    options: &[ReasoningOption],
    stored: Option<&str>,
    effort: Option<ReasoningEffort>,
) -> Option<String> {
    if options.is_empty() {
        return None;
    }
    if let Some(stored) = stored.map(str::trim).filter(|value| !value.is_empty())
        && let Some(option) = options.iter().find(|option| option.value == stored)
    {
        return Some(option.value.clone());
    }
    effort
        .and_then(|effort| options.iter().find(|option| option.effort == Some(effort)))
        .map(|option| option.value.clone())
}

fn apply_overlay_permission_modes(
    state: &mut ProviderStateRes,
    modes: Vec<nacho_contracts::llm::PermissionMode>,
) {
    state.active_permission_modes = modes;
    if let Some(first) = state.active_permission_modes.first()
        && !state
            .active_permission_modes
            .contains(&state.active_permission_mode)
    {
        state.active_permission_mode = *first;
    }
}

fn overlay_needs_resolve(
    ready: bool,
    modalities_known: bool,
    levels: Option<&[ReasoningEffort]>,
    options: &[ReasoningOption],
    choice: &ThreadModel,
) -> bool {
    ready
        && (!modalities_known
            || levels.is_none() && choice.reasoning_effort.is_some()
            || options.is_empty() && choice.reasoning_effort_value.is_some())
}

fn apply_overlay_reasoning(state: &mut ProviderStateRes, choice: &ThreadModel) {
    state.active_reasoning_effort = choice.reasoning_effort;
    state.active_reasoning_effort_value = selected_option_value(
        &state.active_reasoning_options,
        choice.reasoning_effort_value.as_deref(),
        choice.reasoning_effort,
    );
}

fn normalize_overlay_choice(
    state: &ProviderStateRes,
    mut choice: ThreadModel,
) -> ThreadModel {
    let preset = state
        .providers
        .iter()
        .find(|p| p.id == choice.provider_id)
        .or_else(|| {
            state
                .providers
                .iter()
                .find(|p| p.protocol == choice.provider_id)
        });
    if let Some(matched) = preset {
        choice.provider_id = matched.id.clone();
    }
    choice
}

fn overlay_levels(options: &[ReasoningOption]) -> Vec<ReasoningEffort> {
    let mut levels = Vec::new();
    for option in options {
        if let Some(effort) = option.effort
            && !levels.contains(&effort)
        {
            levels.push(effort);
        }
    }
    levels
}

async fn overlay_model<H: Host>(host: &H, state: &mut ProviderStateRes, choice: ThreadModel) {
    let choice = normalize_overlay_choice(state, choice);
    let same_provider = state.active_provider_id == choice.provider_id;
    if same_provider && state.active_model == choice.model {
        apply_overlay_reasoning(state, &choice);
        return;
    }
    if !same_provider {
        state.active_account_id = None;
    }
    let preset = state.providers.iter().find(|p| p.id == choice.provider_id);
    let audio = preset.and_then(|p| p.model_audio.get(&choice.model)).copied();
    let (ready_now, modes, levels, options, vision) = match preset {
        Some(preset) => {
            let native = preset.model_reasoning_options.get(&choice.model).cloned();
            let levels = native.as_deref().map(overlay_levels);
            (
                ready(preset) && preset.models.contains(&choice.model),
                preset.supported_permission_modes.clone(),
                levels.or_else(|| preset.model_reasoning_levels.get(&choice.model).cloned()),
                native.unwrap_or_default(),
                preset.model_vision.get(&choice.model).copied(),
            )
        }
        None => (false, Vec::new(), None, Vec::new(), None),
    };
    state.ready = ready_now;
    apply_overlay_permission_modes(state, modes);
    let inferred = if overlay_needs_resolve(
        state.ready,
        vision.is_some() && audio.is_some(),
        levels.as_deref(),
        &options,
        &choice,
    ) {
        resolve_choice(host, &choice).await.filter(|res| res.ready)
    } else {
        None
    };
    state.active_supports_audio = audio.or_else(|| inferred.as_ref()?.supports_audio);
    state.active_supports_vision = state.ready
        && vision.unwrap_or_else(|| inferred.as_ref().is_some_and(|res| res.supports_vision));
    state.active_reasoning_levels = levels.unwrap_or_else(|| {
        inferred
            .and_then(|res| res.config.reasoning_effort)
            .into_iter()
            .collect()
    });
    state.active_reasoning_options = options;
    state.active_provider_id = choice.provider_id.clone();
    state.active_model = choice.model.clone();
    apply_overlay_reasoning(state, &choice);
}

async fn resolve_choice<H: Host>(host: &H, choice: &ThreadModel) -> Option<ResolveModelRes> {
    let mut response: ResolveModelRes =
        call_json(host, services::PROVIDERS, "resolve_model", choice)
            .await
            .ok()?;
    if response.config.model != choice.model {
        return None;
    }
    if choice.reasoning_effort.is_none() && choice.reasoning_effort_value.is_none() {
        response.config.reasoning_effort = None;
        response.config.reasoning_effort_value = None;
    }
    Some(response)
}

pub(crate) async fn load<H: Host>(host: &H) -> ProvidersView {
    let session_id = state::load(host)
        .await
        .ok()
        .and_then(|studio| studio.selected_session_id);
    load_for_session(host, session_id).await
}

pub(crate) async fn load_for_session<H: Host>(
    host: &H,
    session_id: Option<String>,
) -> ProvidersView {
    let state = thread_state(host, session_id.as_deref())
        .await
        .unwrap_or_else(|_| fallback());
    let pinned = state::load_pinned_models(host).await;
    let engine =
        call_json::<_, _, AgentEngineDescriptor>(host, services::LOOP, "describe", &Value::Null)
            .await
            .ok();
    let voice: nacho_contracts::voice::VoiceStatus =
        call_json(host, services::VOICE, "status", &Value::Null).await.unwrap_or_default();
    ProvidersView {
        voice,
        session_id,
        state,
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

pub(crate) fn selected_reasoning_label(state: &ProviderStateRes) -> String {
    if let Some(value) = state.active_reasoning_effort_value.as_deref()
        && let Some(option) = state
            .active_reasoning_options
            .iter()
            .find(|option| option.value == value)
    {
        return option.label().to_owned();
    }
    if let Some(effort) = state.active_reasoning_effort
        && let Some(option) = state
            .active_reasoning_options
            .iter()
            .find(|option| option.effort == Some(effort))
    {
        return option.label().to_owned();
    }
    reasoning_label(state.active_reasoning_effort).to_owned()
}

pub(crate) fn reasoning_label_for_model(
    preset: Option<&ProviderPreset>,
    model: &str,
    effort: Option<ReasoningEffort>,
    value: Option<&str>,
) -> String {
    let options = preset.and_then(|preset| preset.model_reasoning_options.get(model));
    if let Some(option) = value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .and_then(|value| {
            options.and_then(|options| options.iter().find(|option| option.value == value))
        })
    {
        return option.label().to_owned();
    }
    if let Some(option) = effort.and_then(|effort| {
        options.and_then(|options| {
            options
                .iter()
                .find(|option| option.effort == Some(effort))
        })
    }) {
        return option.label().to_owned();
    }
    reasoning_label(effort).to_owned()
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

pub(crate) fn model_trigger_labels(state: &ProviderStateRes) -> (String, Option<String>) {
    if !state.ready || state.active_model.is_empty() {
        return ("Select model".to_owned(), None);
    }
    let effort = (state.active_reasoning_effort.is_some()
        || state.active_reasoning_effort_value.is_some())
    .then(|| selected_reasoning_label(state));
    (active_model_display(state), effort)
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
    let native_options = provider
        .model_reasoning_options
        .get(model)
        .map(Vec::as_slice)
        .or_else(|| active.then_some(state.active_reasoning_options.as_slice()));
    let mut tags = Vec::new();
    if provider.model_audio.get(model).copied().unwrap_or(active && state.active_supports_audio == Some(true)) {
        tags.push("Audio".to_owned());
    }
    if vision {
        tags.push("Vision".to_owned());
    }
    let has_reasoning = match native_options {
        Some(options) => options
            .iter()
            .any(|option| option.effort != Some(ReasoningEffort::Off)),
        None => levels.iter().any(|level| *level != ReasoningEffort::Off),
    };
    if has_reasoning {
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
            if !model.trim().is_empty() && seen.insert((provider.id.as_str(), model.as_str())) {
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
    let Ok(studio) = state::load(host).await else {
        return not_ready();
    };
    resolve_for_session(host, studio.selected_session_id.as_deref()).await
}

pub(crate) async fn resolve_for_session<H: Host>(host: &H, session_id: Option<&str>) -> Resolved {
    if let Some(id) = session_id {
        match load_thread_model(host, id).await {
            Ok(Some(choice)) => {
                return resolve_choice(host, &choice)
                    .await
                    .map_or_else(not_ready, resolved);
            }
            Err(_) => return not_ready(),
            Ok(None) => {}
        }
    }
    if let Ok(response) =
        call_json::<_, _, ResolveModelRes>(host, services::PROVIDERS, "resolve_model", &Value::Null)
            .await
    {
        return resolved(response);
    }
    fallback_resolve(host).await
}

fn resolved(response: ResolveModelRes) -> Resolved {
    Resolved {
        config: response.config,
        supports_audio: response.supports_audio,
        supports_vision: response.supports_vision,
        context_window: response.context_window,
        ready: response.ready,
    }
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
            reasoning_effort_value: state.active_reasoning_effort_value.clone(),
            account_id: state.active_account_id,
            permission_mode: None,
        },
        supports_audio: state.active_supports_audio,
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
            reasoning_effort_value: None,
            account_id: None,
            permission_mode: None,
        },
        supports_audio: Some(false),
        supports_vision: false,
        context_window: None,
        ready: false,
    }
}
