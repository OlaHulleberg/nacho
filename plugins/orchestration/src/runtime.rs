use nacho_contracts::agent::{
    AgentSource, AutomationSource, LoopCheckpoint, LoopPhase, RunTurnReq, TurnRes,
};
use nacho_contracts::llm::{ModelConfig, PermissionMode, ReasoningEffort};
use nacho_contracts::orchestration::WorkspaceIsolation;
use nacho_contracts::projects::{
    GetSessionProjectReq, GitWorktreeAddReq, GitWorktreeAddRes, GitWorktreeRemoveReq,
    SessionProjectRes, SetSessionRootReq,
};
use nacho_contracts::providers::{KeySource, ProviderPreset, ProviderStateRes, ResolveModelRes};
use nacho_contracts::runtime::{
    GetThreadRuntimeReq, ListRuntimesRes, SetThreadRuntimeReq, ThreadRuntimeRes,
};
use nacho_contracts::sandbox::SandboxSessionReq;
use nacho_contracts::services;
use nacho_contracts::session::{
    CheckpointGetReq, CheckpointGetRes, GetEventsRes,
};
use nacho_contracts::tools::{CancelTurnReq, TurnStatusReq, TurnStatusRes};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, service_unavailable};

const DEFAULT_MAX_STEPS: u32 = 128;
const LOCAL_RUNTIME_ID: &str = "local";

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TargetSpec<'a> {
    pub provider_id: Option<&'a str>,
    pub model: Option<&'a str>,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub permission_mode: Option<PermissionMode>,
}

#[derive(Debug, Clone)]
pub(crate) struct ResolvedTarget {
    pub provider_id: String,
    pub config: ModelConfig,
    pub context_window: Option<u32>,
}

pub(crate) async fn resolve_target<H: Host>(
    host: &H,
    parent_session_id: Option<&str>,
    spec: TargetSpec<'_>,
) -> Result<ResolvedTarget, HostError> {
    if spec.provider_id == Some("mock") {
        let cfg = mock_model_config(Some("mock"), spec.model, spec.reasoning_effort, spec.permission_mode);
        return Ok(ResolvedTarget {
            provider_id: "mock".to_owned(),
            config: cfg,
            context_window: None,
        });
    }
    let parent_cfg = match parent_session_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(sid) => session_model_config(host, sid).await,
        None => None,
    };
    let state = match call_json::<_, _, ProviderStateRes>(
        host,
        services::PROVIDERS,
        "get_state",
        &Value::Null,
    )
    .await
    {
        Ok(state) => Some(state),
        Err(error) if service_unavailable(&error) => None,
        Err(error) => return Err(error),
    };
    if let Some(state) = state {
        return resolve_with_state(host, &state, parent_cfg.as_ref(), spec).await;
    }
    resolve_without_state(host, parent_cfg, spec).await
}

pub(crate) async fn resolve_target_for_session<H: Host>(
    host: &H,
    session_id: &str,
    spec: TargetSpec<'_>,
) -> Result<ResolvedTarget, HostError> {
    if spec.provider_id.is_none()
        && spec.model.is_none()
        && spec.reasoning_effort.is_none()
        && spec.permission_mode.is_none()
        && let Some(existing) = session_model_config(host, session_id).await
    {
        return Ok(ResolvedTarget {
            provider_id: existing.provider.clone(),
            config: existing,
            context_window: None,
        });
    }
    resolve_target(host, Some(session_id), spec).await
}

struct ReasoningSelection<'a> {
    preset: &'a ProviderPreset,
    state: &'a ProviderStateRes,
    parent_cfg: Option<&'a ModelConfig>,
    same_provider: bool,
    model: &'a str,
}

struct ResolveCheck<'a> {
    preset: &'a ProviderPreset,
    parent_perm: PermissionMode,
    spec: TargetSpec<'a>,
    model: Option<&'a str>,
    reasoning: Option<ReasoningEffort>,
}

async fn resolve_with_state<H: Host>(
    host: &H,
    state: &ProviderStateRes,
    parent_cfg: Option<&ModelConfig>,
    spec: TargetSpec<'_>,
) -> Result<ResolvedTarget, HostError> {
    let parent_perm = parent_cfg
        .and_then(|c| c.permission_mode)
        .unwrap_or(state.active_permission_mode);
    check_permission_ceiling(spec.permission_mode, parent_perm)?;
    let parent_preset = parent_cfg.and_then(|c| find_preset_for_config(&state.providers, c));
    let Some(preset) = select_preset(state, parent_preset, spec.provider_id)? else {
        return missing_preset_target(parent_cfg, spec, parent_perm);
    };
    let same_provider = parent_preset.is_some_and(|p| p.id == preset.id);
    let model = select_model(preset, state, parent_cfg, same_provider, spec.model)?;
    let selection = ReasoningSelection {
        preset,
        state,
        parent_cfg,
        same_provider,
        model: model.as_deref().unwrap_or(""),
    };
    let reasoning = select_reasoning(&selection, spec.reasoning_effort)?;
    let reasoning_effort_value = if spec.reasoning_effort.is_some() {
        None
    } else {
        select_native_reasoning_value(
            preset,
            state,
            parent_cfg,
            same_provider,
            model.as_deref().unwrap_or(""),
        )
    };
    let perm = select_permission_mode(preset, spec.permission_mode, parent_perm)?;
    let account_id = same_provider
        .then(|| parent_cfg.and_then(|c| c.account_id.clone()))
        .flatten();
    let request = json!({
        "provider_id": &preset.id,
        "model": model,
        "reasoning_effort": reasoning,
        "reasoning_effort_value": reasoning_effort_value,
        "permission_mode": perm,
        "account_id": account_id,
    });
    let res: ResolveModelRes =
        call_json(host, services::PROVIDERS, "resolve_model", &request).await?;
    let check = ResolveCheck {
        preset,
        parent_perm,
        spec,
        model: model.as_deref(),
        reasoning,
    };
    validate_resolved(&res, &check)?;
    Ok(ResolvedTarget {
        provider_id: preset.id.clone(),
        config: res.config,
        context_window: res.context_window,
    })
}

fn missing_preset_target(
    parent_cfg: Option<&ModelConfig>,
    spec: TargetSpec<'_>,
    parent_perm: PermissionMode,
) -> Result<ResolvedTarget, HostError> {
    if !has_explicit_model_target(spec)
        && let Some(cfg) = parent_cfg
    {
        return Ok(inherit_raw_checkpoint(cfg, spec, parent_perm));
    }
    Err(HostError::new(
        "provider_not_ready",
        "No ready model provider is configured. Call orchestrator_capabilities to inspect available providers.",
    ))
}

fn validate_resolved(res: &ResolveModelRes, check: &ResolveCheck<'_>) -> Result<(), HostError> {
    if !res.ready || res.config.provider.is_empty() || res.config.model.is_empty() {
        return Err(HostError::new(
            "provider_not_ready",
            format!(
                "Provider `{}` ({}) is not ready.",
                check.preset.id, check.preset.label
            ),
        ));
    }
    if let Some(perm) = res.config.permission_mode
        && perm > check.parent_perm
    {
        return Err(permission_exceeds(perm, check.parent_perm));
    }
    validate_explicit_model(res, check)?;
    validate_explicit_reasoning(res, check)
}

fn validate_explicit_model(
    res: &ResolveModelRes,
    check: &ResolveCheck<'_>,
) -> Result<(), HostError> {
    let Some(wanted) = check
        .spec
        .model
        .map(str::trim)
        .filter(|model| !model.is_empty())
    else {
        return Ok(());
    };
    if res.config.model.eq_ignore_ascii_case(wanted) {
        return Ok(());
    }
    Err(HostError::new(
        "invalid_model",
        format!(
            "Provider `{}` resolved a different model than requested.",
            check.preset.id
        ),
    ))
}

fn select_native_reasoning_value(
    preset: &ProviderPreset,
    state: &ProviderStateRes,
    parent_cfg: Option<&ModelConfig>,
    same_provider: bool,
    model: &str,
) -> Option<String> {
    if same_provider
        && let Some(parent) = parent_cfg
        && parent.model.trim().eq_ignore_ascii_case(model.trim())
    {
        return parent.reasoning_effort_value.clone();
    }
    if preset.id == state.active_provider_id
        && state.active_model.trim().eq_ignore_ascii_case(model.trim())
    {
        return state.active_reasoning_effort_value.clone();
    }
    None
}

fn validate_explicit_reasoning(
    res: &ResolveModelRes,
    check: &ResolveCheck<'_>,
) -> Result<(), HostError> {
    if check.spec.reasoning_effort.is_none() {
        return Ok(());
    }
    if res.config.reasoning_effort == check.reasoning {
        return Ok(());
    }
    let model = check.model.unwrap_or_default();
    Err(HostError::new(
        "invalid_reasoning_effort",
        format!(
            "Requested reasoning effort is not supported by `{model}` on `{}`.",
            check.preset.id
        ),
    ))
}

async fn resolve_without_state<H: Host>(
    host: &H,
    parent_cfg: Option<ModelConfig>,
    spec: TargetSpec<'_>,
) -> Result<ResolvedTarget, HostError> {
    let parent_perm = parent_cfg
        .as_ref()
        .and_then(|c| c.permission_mode)
        .unwrap_or_default();
    check_permission_ceiling(spec.permission_mode, parent_perm)?;
    let reasoning_effort_value = if spec.reasoning_effort.is_none() {
        parent_cfg
            .as_ref()
            .and_then(|cfg| cfg.reasoning_effort_value.clone())
    } else {
        None
    };
    let request = json!({
        "provider_id": spec.provider_id,
        "model": spec.model,
        "reasoning_effort": spec.reasoning_effort,
        "reasoning_effort_value": reasoning_effort_value,
        "permission_mode": spec.permission_mode.or(parent_cfg.as_ref().and_then(|c| c.permission_mode)),
    });
    match call_json::<_, _, ResolveModelRes>(host, services::PROVIDERS, "resolve_model", &request)
        .await
    {
        Ok(res) if res.ready && !res.config.provider.is_empty() && !res.config.model.is_empty() => {
            let pid = spec
                .provider_id
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| res.config.provider.clone());
            Ok(ResolvedTarget {
                provider_id: pid,
                config: res.config,
                context_window: res.context_window,
            })
        }
        Ok(_) => fallback_checkpoint_or_err(parent_cfg, spec, parent_perm, false),
        Err(error) if service_unavailable(&error) => {
            fallback_checkpoint_or_err(parent_cfg, spec, parent_perm, true)
        }
        Err(error) => Err(error),
    }
}

fn has_explicit_model_target(spec: TargetSpec<'_>) -> bool {
    [
        spec.provider_id.map(str::trim).filter(|value| !value.is_empty()),
        spec.model.map(str::trim).filter(|value| !value.is_empty()),
    ]
    .into_iter()
    .any(|value| value.is_some())
        || spec.reasoning_effort.is_some()
}

fn fallback_checkpoint_or_err(
    parent_cfg: Option<ModelConfig>,
    spec: TargetSpec<'_>,
    parent_perm: PermissionMode,
    allow_mock: bool,
) -> Result<ResolvedTarget, HostError> {
    if let Some(cfg) = parent_cfg {
        let provider_same = spec
            .provider_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .is_none_or(|wanted| wanted.eq_ignore_ascii_case(&cfg.provider));
        let model_same = spec
            .model
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .is_none_or(|wanted| wanted.eq_ignore_ascii_case(&cfg.model));
        if provider_same && model_same {
            return Ok(inherit_raw_checkpoint(&cfg, spec, parent_perm));
        }
    }
    if allow_mock && !has_explicit_model_target(spec) {
        let cfg = mock_model_config(
            spec.provider_id,
            spec.model,
            spec.reasoning_effort,
            spec.permission_mode.or(Some(parent_perm)),
        );
        return Ok(ResolvedTarget {
            provider_id: cfg.provider.clone(),
            config: cfg,
            context_window: None,
        });
    }
    Err(HostError::new(
        "provider_not_ready",
        "No ready model provider is configured for the requested target.",
    ))
}

fn inherit_raw_checkpoint(
    parent_cfg: &ModelConfig,
    spec: TargetSpec<'_>,
    parent_perm: PermissionMode,
) -> ResolvedTarget {
    let mut cfg = parent_cfg.clone();
    if let Some(model) = spec.model.map(str::trim).filter(|m| !m.is_empty()) {
        if !cfg.model.eq_ignore_ascii_case(model) {
            cfg.reasoning_effort_value = None;
        }
        cfg.model = model.to_owned();
    }
    if let Some(effort) = spec.reasoning_effort {
        cfg.reasoning_effort = Some(effort);
        cfg.reasoning_effort_value = None;
    }
    cfg.permission_mode = Some(spec.permission_mode.unwrap_or(parent_perm));
    ResolvedTarget {
        provider_id: cfg.provider.clone(),
        config: cfg,
        context_window: None,
    }
}

fn check_permission_ceiling(
    requested: Option<PermissionMode>,
    parent_perm: PermissionMode,
) -> Result<(), HostError> {
    if let Some(perm) = requested
        && perm > parent_perm
    {
        return Err(permission_exceeds(perm, parent_perm));
    }
    Ok(())
}

fn permission_exceeds(requested: PermissionMode, parent_perm: PermissionMode) -> HostError {
    HostError::new(
        "permission_mode_exceeds_parent",
        format!(
            "Requested permission_mode `{}` exceeds parent's `{}`. Omit permission_mode to inherit or choose `{}` or narrower.",
            requested.as_str(),
            parent_perm.as_str(),
            parent_perm.as_str(),
        ),
    )
}

fn select_preset<'a>(
    state: &'a ProviderStateRes,
    parent_preset: Option<&'a ProviderPreset>,
    explicit_provider: Option<&str>,
) -> Result<Option<&'a ProviderPreset>, HostError> {
    if let Some(wanted) = explicit_provider.map(str::trim).filter(|s| !s.is_empty()) {
        let Some(found) = find_preset_by_selector(&state.providers, wanted) else {
            return Err(HostError::new(
                "unknown_provider",
                format!(
                    "Unknown provider `{wanted}`. Ready providers: {}. Call orchestrator_capabilities to inspect available targets.",
                    ready_provider_summary(&state.providers)
                ),
            ));
        };
        if found.key_source == KeySource::Missing {
            return Err(HostError::new(
                "provider_not_ready",
                format!(
                    "Provider `{}` ({}) is not connected. Ready providers: {}.",
                    found.id,
                    found.label,
                    ready_provider_summary(&state.providers)
                ),
            ));
        }
        return Ok(Some(found));
    }
    if let Some(parent) = parent_preset
        && parent.key_source != KeySource::Missing
    {
        return Ok(Some(parent));
    }
    Ok(state
        .providers
        .iter()
        .find(|p| p.id == state.active_provider_id && p.key_source != KeySource::Missing))
}

fn select_model(
    preset: &ProviderPreset,
    state: &ProviderStateRes,
    parent_cfg: Option<&ModelConfig>,
    same_provider: bool,
    explicit_model: Option<&str>,
) -> Result<Option<String>, HostError> {
    if let Some(wanted) = explicit_model.map(str::trim).filter(|s| !s.is_empty()) {
        return select_explicit_model(preset, wanted).map(Some);
    }
    if same_provider
        && let Some(model) = parent_cfg
            .map(|c| c.model.trim())
            .filter(|m| !m.is_empty())
        && (preset.models.is_empty() || model_in_preset(preset, model))
    {
        return Ok(Some(canonical_model(preset, model)));
    }
    Ok(default_model(preset, state))
}

fn select_explicit_model(preset: &ProviderPreset, wanted: &str) -> Result<String, HostError> {
    if preset.models.is_empty() {
        return Ok(wanted.to_owned());
    }
    if let Some(canonical) = canonical_model_if_present(preset, wanted) {
        return Ok(canonical);
    }
    let sample = preset
        .models
        .iter()
        .take(12)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    Err(HostError::new(
        "invalid_model",
        format!(
            "Model `{wanted}` is not available on provider `{}` ({}). Sample models: {sample}. Call orchestrator_capabilities for the full list.",
            preset.id, preset.label
        ),
    ))
}

fn default_model(preset: &ProviderPreset, state: &ProviderStateRes) -> Option<String> {
    let active = state.active_model.trim();
    if preset.id == state.active_provider_id
        && !active.is_empty()
        && (preset.models.is_empty() || model_in_preset(preset, active))
    {
        return Some(canonical_model(preset, active));
    }
    preset.models.first().cloned()
}

fn canonical_model(preset: &ProviderPreset, model: &str) -> String {
    canonical_model_if_present(preset, model).unwrap_or_else(|| model.trim().to_owned())
}

fn canonical_model_if_present(preset: &ProviderPreset, model: &str) -> Option<String> {
    preset
        .models
        .iter()
        .find(|candidate| candidate.eq_ignore_ascii_case(model.trim()))
        .cloned()
}

fn model_in_preset(preset: &ProviderPreset, model: &str) -> bool {
    canonical_model_if_present(preset, model).is_some()
}

fn reasoning_levels<'a>(
    preset: &'a ProviderPreset,
    model: &str,
) -> Option<&'a Vec<ReasoningEffort>> {
    let trimmed = model.trim();
    preset.model_reasoning_levels.get(trimmed).or_else(|| {
        preset
            .model_reasoning_levels
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(trimmed))
            .map(|(_, levels)| levels)
    })
}

fn select_reasoning(
    selection: &ReasoningSelection<'_>,
    explicit_reasoning: Option<ReasoningEffort>,
) -> Result<Option<ReasoningEffort>, HostError> {
    if let Some(wanted) = explicit_reasoning {
        return validate_explicit_reasoning_selection(selection, wanted).map(Some);
    }
    if selection.same_provider
        && let Some(parent) = selection.parent_cfg
        && parent
            .model
            .trim()
            .eq_ignore_ascii_case(selection.model.trim())
    {
        return Ok(match reasoning_levels(selection.preset, selection.model) {
            Some(levels) => parent
                .reasoning_effort
                .filter(|effort| levels.contains(effort)),
            None => parent.reasoning_effort,
        });
    }
    if selection.preset.id == selection.state.active_provider_id
        && let Some(levels) = reasoning_levels(selection.preset, selection.model)
    {
        return Ok(selection
            .state
            .active_reasoning_effort
            .filter(|effort| levels.contains(effort)));
    }
    Ok(None)
}

fn validate_explicit_reasoning_selection(
    selection: &ReasoningSelection<'_>,
    wanted: ReasoningEffort,
) -> Result<ReasoningEffort, HostError> {
    let levels = reasoning_levels(selection.preset, selection.model);
    if levels.is_some_and(|allowed| allowed.contains(&wanted)) {
        return Ok(wanted);
    }
    let allowed = levels
        .map(|values| {
            values
                .iter()
                .map(|level| level.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "none".to_owned());
    Err(HostError::new(
        "invalid_reasoning_effort",
        format!(
            "Reasoning effort `{}` is not supported by `{}` on `{}`. Supported levels: {allowed}.",
            wanted.as_str(),
            selection.model,
            selection.preset.id
        ),
    ))
}

fn select_permission_mode(
    preset: &ProviderPreset,
    explicit: Option<PermissionMode>,
    parent_perm: PermissionMode,
) -> Result<PermissionMode, HostError> {
    if let Some(wanted) = explicit {
        if !preset.supported_permission_modes.is_empty()
            && !preset.supported_permission_modes.contains(&wanted)
        {
            let allowed = preset
                .supported_permission_modes
                .iter()
                .map(|m| m.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(HostError::new(
                "invalid_permission_mode",
                format!(
                    "Permission mode `{}` is not supported by `{}`. Supported modes: {allowed}.",
                    wanted.as_str(),
                    preset.id
                ),
            ));
        }
        return Ok(wanted);
    }
    Ok(parent_perm)
}

fn find_preset_by_selector<'a>(
    providers: &'a [ProviderPreset],
    selector: &str,
) -> Option<&'a ProviderPreset> {
    if let Some(exact) = providers.iter().find(|p| p.id == selector) {
        return Some(exact);
    }
    if let Some(ci) = providers.iter().find(|p| p.id.eq_ignore_ascii_case(selector)) {
        return Some(ci);
    }
    let proto_matches: Vec<&ProviderPreset> = providers
        .iter()
        .filter(|p| p.protocol.eq_ignore_ascii_case(selector))
        .collect();
    if proto_matches.len() == 1 {
        return proto_matches.first().copied();
    }
    let label_matches: Vec<&ProviderPreset> = providers
        .iter()
        .filter(|p| p.label.eq_ignore_ascii_case(selector))
        .collect();
    if label_matches.len() == 1 {
        return label_matches.first().copied();
    }
    None
}

pub(crate) fn find_preset_for_config<'a>(
    providers: &'a [ProviderPreset],
    cfg: &ModelConfig,
) -> Option<&'a ProviderPreset> {
    if let Some(exact) = providers.iter().find(|p| p.id == cfg.provider) {
        return Some(exact);
    }
    if let Some(ci) = providers
        .iter()
        .find(|p| p.id.eq_ignore_ascii_case(&cfg.provider))
    {
        return Some(ci);
    }
    let matches: Vec<&ProviderPreset> = providers
        .iter()
        .filter(|p| p.protocol.eq_ignore_ascii_case(&cfg.provider))
        .collect();
    if matches.len() == 1 {
        return matches.first().copied();
    }
    matches
        .iter()
        .copied()
        .find(|preset| preset_base_url_matches(preset, cfg) && model_in_preset(preset, &cfg.model))
        .or_else(|| {
            matches
                .iter()
                .copied()
                .find(|preset| preset_base_url_matches(preset, cfg))
        })
        .or_else(|| {
            matches
                .iter()
                .copied()
                .find(|preset| model_in_preset(preset, &cfg.model))
        })
}

fn preset_effective_base_url(preset: &ProviderPreset) -> &str {
    preset
        .base_url_override
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| preset.default_base_url.trim())
}

fn normalize_base_url(url: &str) -> &str {
    url.trim().trim_end_matches('/')
}

fn preset_base_url_matches(preset: &ProviderPreset, cfg: &ModelConfig) -> bool {
    let Some(cfg_url) = cfg
        .base_url
        .as_deref()
        .map(normalize_base_url)
        .filter(|url| !url.is_empty())
    else {
        return false;
    };
    let preset_url = normalize_base_url(preset_effective_base_url(preset));
    !preset_url.is_empty() && preset_url.eq_ignore_ascii_case(cfg_url)
}

fn ready_provider_summary(providers: &[ProviderPreset]) -> String {
    let ids: Vec<&str> = providers
        .iter()
        .filter(|p| p.key_source != KeySource::Missing)
        .map(|p| p.id.as_str())
        .collect();
    if ids.is_empty() {
        "none".to_owned()
    } else {
        ids.join(", ")
    }
}

pub(crate) async fn session_checkpoint<H: Host>(
    host: &H,
    session_id: &str,
) -> Option<LoopCheckpoint> {
    try_checkpoint(host, session_id).await.ok().flatten()
}

pub(crate) async fn try_checkpoint(
    host: &impl Host,
    session_id: &str,
) -> Result<Option<LoopCheckpoint>, HostError> {
    let req = CheckpointGetReq {
        session_id: session_id.into(),
    };
    let res: CheckpointGetRes = call_json(host, services::SESSION, "get_checkpoint", &req).await?;
    res.checkpoint.map(crate::host::decode).transpose()
}

pub(crate) async fn session_waiting_approval<H: Host>(host: &H, session_id: &str) -> bool {
    session_checkpoint(host, session_id)
        .await
        .is_some_and(|checkpoint| matches!(checkpoint.phase, LoopPhase::PendingApproval { .. }))
}

pub(crate) async fn session_model_config<H: Host>(host: &H, session_id: &str) -> Option<ModelConfig> {
    let req = CheckpointGetReq {
        session_id: session_id.to_owned(),
    };
    let res: CheckpointGetRes =
        call_json(host, services::SESSION, "get_checkpoint", &req)
            .await
            .ok()?;
    let checkpoint = serde_json::from_value::<LoopCheckpoint>(res.checkpoint?).ok()?;
    if checkpoint.model_config.provider.is_empty() || checkpoint.model_config.model.is_empty() {
        return None;
    }
    Some(checkpoint.model_config)
}

fn mock_model_config(
    provider_id: Option<&str>,
    model: Option<&str>,
    reasoning_effort: Option<ReasoningEffort>,
    permission_mode: Option<PermissionMode>,
) -> ModelConfig {
    ModelConfig {
        provider: provider_id.unwrap_or("mock").to_owned(),
        model: model.unwrap_or("mock-model").to_owned(),
        base_url: None,
        api_key: None,
        max_tokens: None,
        reasoning_effort,
        reasoning_effort_value: None,
        service_tier: None,
        account_id: None,
        permission_mode,
    }
}

pub(crate) async fn bind_project<H: Host>(
    host: &H,
    parent_session_id: Option<&str>,
    target_session_id: &str,
    explicit_project_id: Option<&str>,
) {
    let project_id = match explicit_project_id.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => Some(id.to_owned()),
        None => parent_project_id(host, parent_session_id).await,
    };
    let Some(project_id) = project_id else {
        return;
    };
    if zone_gate(
        host,
        target_session_id,
        "workspaces.allowed_projects",
        Some(&project_id),
    )
    .await
    .is_err()
    {
        return;
    }
    let req = json!({ "session_id": target_session_id, "project_id": project_id });
    let _ = host.call(services::PROJECTS, "bind_session", req).await;
}

pub(crate) async fn parent_project_id<H: Host>(
    host: &H,
    parent_session_id: Option<&str>,
) -> Option<String> {
    let parent = parent_session_id?;
    let req = GetSessionProjectReq {
        session_id: parent.to_owned(),
    };
    let res: SessionProjectRes =
        call_json(host, services::PROJECTS, "get_session_project", &req)
            .await
            .ok()?;
    res.project.map(|project| project.id)
}

pub(crate) async fn save_thread_model<H: Host>(
    host: &H,
    session_id: &str,
    resolved: &ResolvedTarget,
) {
    let value = json!({
        "provider_id": resolved.provider_id,
        "model": resolved.config.model,
        "reasoning_effort": resolved.config.reasoning_effort,
        "reasoning_effort_value": resolved.config.reasoning_effort_value,
    });
    let _ = host
        .call(
            services::STORAGE,
            "kv_put",
            json!({
                "namespace": "thread_model",
                "key": session_id,
                "value": value,
            }),
        )
        .await;
}

pub(crate) async fn create_worktree<H: Host>(
    host: &H,
    parent_session_id: &str,
    task_id: &str,
    child_session_id: &str,
    effective_runtime_id: Option<&str>,
) -> Result<(String, String), HostError> {
    if let Some(rt) = effective_runtime_id.map(str::trim).filter(|s| !s.is_empty())
        && rt != LOCAL_RUNTIME_ID
    {
        return Err(HostError::new(
            "worktree_unsupported_runtime",
            format!(
                "Worktree isolation is currently supported only on local workspaces (target runtime is `{rt}`). Use isolation `shared` on remote runtimes."
            ),
        ));
    }
    let req = GetSessionProjectReq {
        session_id: parent_session_id.to_owned(),
    };
    let res: SessionProjectRes =
        call_json(host, services::PROJECTS, "get_session_project", &req)
            .await
            .map_err(|_| {
                HostError::new(
                    "worktree_unavailable",
                    "Worktree isolation requires a project workspace bound to the parent session.",
                )
            })?;
    let Some(project) = res.project else {
        return Err(HostError::new(
            "worktree_unavailable",
            "Parent session has no bound project workspace; cannot create a Git worktree.",
        ));
    };
    let branch = format!("nacho/{task_id}");
    let path = worktree_dir(task_id);
    let add = GitWorktreeAddReq {
        root: project.root_path,
        branch: branch.clone(),
        path,
    };
    let created: GitWorktreeAddRes =
        call_json(host, services::GIT_LOCAL, "worktree_add", &add).await?;
    let set_root = SetSessionRootReq {
        session_id: child_session_id.to_owned(),
        root_path: Some(created.path.clone()),
    };
    let _ = call_json::<_, _, Value>(host, services::PROJECTS, "set_session_root", &set_root).await;
    Ok((created.path, created.branch))
}

fn worktree_dir(task_id: &str) -> String {
    std::env::temp_dir()
        .join("nacho-worktrees")
        .join(task_id)
        .to_string_lossy()
        .into_owned()
}

pub(crate) async fn cleanup_worktree<H: Host>(
    host: &H,
    parent_session_id: &str,
    child_session_id: &str,
    worktree_path: Option<&str>,
    worktree_branch: Option<&str>,
) {
    let Some(path) = worktree_path.filter(|p| !p.trim().is_empty()) else {
        return;
    };
    let clear = SetSessionRootReq {
        session_id: child_session_id.to_owned(),
        root_path: None,
    };
    let _ = call_json::<_, _, Value>(host, services::PROJECTS, "set_session_root", &clear).await;
    let req = GetSessionProjectReq {
        session_id: parent_session_id.to_owned(),
    };
    let Ok(res) =
        call_json::<_, _, SessionProjectRes>(host, services::PROJECTS, "get_session_project", &req)
            .await
    else {
        return;
    };
    let Some(project) = res.project else {
        return;
    };
    let remove = GitWorktreeRemoveReq {
        root: project.root_path,
        path: path.to_owned(),
        branch: worktree_branch.map(str::to_owned),
    };
    let _ = call_json::<_, _, Value>(host, services::GIT_LOCAL, "worktree_remove", &remove).await;
}

pub(crate) fn validate_isolation(
    isolation: WorkspaceIsolation,
    runtime_id: Option<&str>,
) -> Result<(), HostError> {
    let runtime = runtime_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or(LOCAL_RUNTIME_ID);
    match isolation {
        WorkspaceIsolation::Sandbox if runtime == LOCAL_RUNTIME_ID => Err(HostError::new(
            "sandbox_unsupported_runtime",
            "Sandbox isolation requires a remote runtime. Use worktree locally.",
        )),
        WorkspaceIsolation::Worktree if runtime != LOCAL_RUNTIME_ID => Err(HostError::new(
            "worktree_unsupported_runtime",
            format!("Worktree isolation requires a local runtime. Use sandbox on {runtime}."),
        )),
        _ => Ok(()),
    }
}

pub(crate) async fn bootstrap_sandbox_workspace(
    host: &impl Host,
    parent_session_id: &str,
    child_session_id: &str,
) -> Result<(), HostError> {
    let req = json!({"parent_session_id": parent_session_id, "child_session_id": child_session_id});
    call_void(host, services::EXEC, "bootstrap_sandbox_workspace", &req).await
}

pub(crate) async fn cleanup_sandbox(
    host: &impl Host,
    isolation: WorkspaceIsolation,
    child_session_id: &str,
) {
    if isolation == WorkspaceIsolation::Sandbox {
        let req = SandboxSessionReq {
            session_id: child_session_id.to_owned(),
        };
        let _ = call_void(host, services::SANDBOXES, "sleep_compute", &req).await;
    }
}

pub(crate) async fn resolve_runtime_id(
    host: &impl Host,
    parent: Option<&str>,
    explicit: Option<&str>,
) -> Result<Option<String>, HostError> {
    let result = select_runtime_id(host, parent, explicit).await?;
    if let Some(id) = parent
        && result.as_deref().is_none_or(|r| r == "local")
    {
        zone_gate(host, id, "runtime.allow_local", None).await?;
    }
    Ok(result)
}

async fn select_runtime_id<H: Host>(
    host: &H,
    parent_session_id: Option<&str>,
    explicit_runtime_id: Option<&str>,
) -> Result<Option<String>, HostError> {
    let explicit = explicit_runtime_id
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let runtimes = call_json::<_, _, ListRuntimesRes>(host, services::RUNTIMES, "list", &Value::Null)
        .await;
    let listed = match runtimes {
        Ok(res) => Some(res),
        Err(error) if service_unavailable(&error) => None,
        Err(error) => return Err(error),
    };
    if let Some(wanted) = explicit {
        validate_known_runtime(listed.as_ref(), wanted)?;
        return Ok(Some(wanted.to_owned()));
    }
    if let Some(inherited) = parent_runtime_id(host, parent_session_id).await {
        return Ok(Some(inherited));
    }
    Ok(listed.and_then(|res| {
        (!res.default_runtime_id.trim().is_empty()).then_some(res.default_runtime_id)
    }))
}

fn validate_known_runtime(listed: Option<&ListRuntimesRes>, wanted: &str) -> Result<(), HostError> {
    let Some(listed) = listed else {
        if wanted == LOCAL_RUNTIME_ID {
            return Ok(());
        }
        return Err(HostError::new(
            "unknown_runtime",
            format!("Unknown runtime `{wanted}`. Runtime registry is unavailable."),
        ));
    };
    let found = listed
        .runtimes
        .iter()
        .find(|runtime| runtime.id == wanted && runtime.enabled);
    if found.is_some() {
        return Ok(());
    }
    Err(HostError::new(
        "unknown_runtime",
        format!("Unknown runtime `{wanted}`. Call orchestrator_capabilities to inspect available runtimes."),
    ))
}

pub(crate) async fn bind_runtime_id<H: Host>(
    host: &H,
    target_session_id: &str,
    runtime_id: Option<&str>,
) {
    let Some(runtime_id) = runtime_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return;
    };
    let req = SetThreadRuntimeReq {
        session_id: target_session_id.to_owned(),
        runtime_id: runtime_id.to_owned(),
    };
    let _ = call_json::<_, _, Value>(host, services::RUNTIMES, "set_thread_runtime", &req).await;
}

pub(crate) async fn parent_runtime_id<H: Host>(
    host: &H,
    parent_session_id: Option<&str>,
) -> Option<String> {
    let parent = parent_session_id?;
    let req = GetThreadRuntimeReq {
        session_id: parent.to_owned(),
    };
    let res: ThreadRuntimeRes =
        call_json(host, services::RUNTIMES, "get_thread_runtime", &req)
            .await
            .ok()?;
    (!res.runtime_id.is_empty()).then_some(res.runtime_id)
}

pub(crate) struct TurnSource {
    pub channel_notice: Option<nacho_contracts::channels::ChannelNoticeSource>,
    pub automation: Option<AutomationSource>,
    pub agent: Option<AgentSource>,
}

pub(crate) async fn run_session_turn<H: Host>(
    host: &H,
    session_id: &str,
    prompt: String,
    target: ResolvedTarget,
    source: TurnSource,
) -> Result<TurnRes, HostError> {
    let request = RunTurnReq {
        channel_notice: source.channel_notice,
        queue_if_busy: false,
        automation: source.automation,
        agent: source.agent,
        session_id: session_id.to_owned(),
        prompt,
        audio: Vec::new(),
        images: Vec::new(),
        attachments: Vec::new(),
        model_config: target.config,
        max_steps: DEFAULT_MAX_STEPS,
        step_budget: None,
        supports_audio: None,
        supports_vision: None,
        context_window: target.context_window,
    };
    match call_json::<_, _, TurnRes>(host, services::RUNTIMES, "run_turn", &request).await {
        Ok(turn) => Ok(turn),
        Err(error) if service_unavailable(&error) => {
            if let Some(fut) = host.run_local_turn(request.clone()) {
                return fut.await;
            }
            call_json(host, services::LOOP, "run_turn", &request).await
        }
        Err(error) => Err(error),
    }
}

pub(crate) async fn resume_session_turn(
    host: &impl Host,
    session_id: &str,
) -> Result<TurnRes, HostError> {
    let request = nacho_contracts::agent::ResumeReq {
        session_id: session_id.to_owned(),
        step_budget: None,
    };
    match call_json(host, services::RUNTIMES, "resume", &request).await {
        Err(error) if service_unavailable(&error) => {
            if let Some(future) = host.resume_local_turn(request.clone()) {
                return future.await;
            }
            call_json(host, services::LOOP, "resume", &request).await
        }
        result => result,
    }
}

pub(crate) async fn cancel_session_turn<H: Host>(host: &H, session_id: &str) {
    let req = CancelTurnReq {
        session_id: session_id.to_owned(),
    };
    if let Err(error) =
        call_json::<_, _, Value>(host, services::RUNTIMES, "cancel_turn", &req).await
        && service_unavailable(&error)
    {
        let _ = call_json::<_, _, Value>(host, services::LOOP, "cancel_turn", &req).await;
    }
}

pub(crate) async fn is_session_running<H: Host>(host: &H, session_id: &str) -> bool {
    try_is_session_running(host, session_id).await.unwrap_or(false)
}

pub(crate) async fn try_is_session_running<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<bool, HostError> {
    let req = TurnStatusReq {
        session_id: session_id.to_owned(),
    };
    match call_json::<_, _, TurnStatusRes>(host, services::RUNTIMES, "turn_status", &req).await {
        Err(error) if service_unavailable(&error) => {
            call_json::<_, _, TurnStatusRes>(host, services::LOOP, "turn_status", &req).await
        }
        result => result,
    }
    .map(|res| res.running)
}

const SUMMARY_TAIL_LIMIT: usize = 64;

pub(crate) async fn latest_summary<H: Host>(host: &H, session_id: &str) -> Option<String> {
    let req = json!({
        "session_id": session_id,
        "after_seq": 0,
        "before_seq": i64::MAX as u64,
        "limit": SUMMARY_TAIL_LIMIT,
    });
    let res: GetEventsRes = call_json(host, services::SESSION, "get_events", &req)
        .await
        .ok()?;
    res.events
        .iter()
        .rev()
        .find(|event| {
            matches!(
                event.kind.as_str(),
                "assistant_message" | "empty_response" | "error"
            )
        })
        .and_then(|event| event.payload.get("content").and_then(Value::as_str))
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

async fn zone_gate(
    host: &impl Host,
    id: &str,
    spec: &str,
    item: Option<&str>,
) -> Result<(), HostError> {
    let query = json!({"session_id":id,"spec_id":spec,"item":item});
    match host.call(services::PERMISSIONS, "evaluate", query).await {
        Ok(v) if v["allowed"] == true => return Ok(()),
        Err(e)
            if matches!(e.code.as_str(), "service_not_found" | "unknown_service")
                || e.message
                    .contains("service 'service.permissions' not found") =>
        {
            let meta = host
                .call(services::SESSION, "get_session", json!({"id":id}))
                .await?;
            if meta["session"]["zone_id"] == "root" {
                return Ok(());
            }
        }
        _ => {}
    }
    Err(HostError::new("zone_forbidden", spec))
}
