use nacho_contracts::agent::{LoopCheckpoint, RunTurnReq, TurnRes};
use nacho_contracts::llm::{ModelConfig, PermissionMode, ReasoningEffort};
use nacho_contracts::projects::{
    GetSessionProjectReq, GitWorktreeAddReq, GitWorktreeAddRes, GitWorktreeRemoveReq,
    SessionProjectRes, SetSessionRootReq,
};
use nacho_contracts::providers::{KeySource, ProviderPreset, ProviderStateRes, ResolveModelRes};
use nacho_contracts::runtime::{GetThreadRuntimeReq, SetThreadRuntimeReq, ThreadRuntimeRes};
use nacho_contracts::services;
use nacho_contracts::session::{
    CheckpointGetReq, CheckpointGetRes, GetEventsReq, GetEventsRes,
};
use nacho_contracts::tools::{CancelTurnReq, TurnStatusReq, TurnStatusRes};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, service_unavailable};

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
        });
    }
    resolve_target(host, Some(session_id), spec).await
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
        if let Some(cfg) = parent_cfg {
            return Ok(inherit_raw_checkpoint(cfg, spec, parent_perm));
        }
        return Err(HostError::new(
            "provider_not_ready",
            "No ready model provider is configured. Call orchestrator_capabilities to inspect available providers.",
        ));
    };
    let same_provider = parent_preset.is_some_and(|p| p.id == preset.id);
    let model = select_model(preset, parent_cfg, same_provider, spec.model)?;
    let reasoning = select_reasoning(
        preset,
        parent_cfg,
        same_provider,
        model.as_deref(),
        spec.reasoning_effort,
    )?;
    let perm = select_permission_mode(preset, spec.permission_mode, parent_perm)?;
    let account_id = same_provider
        .then(|| parent_cfg.and_then(|c| c.account_id.clone()))
        .flatten();
    let request = json!({
        "provider_id": &preset.id,
        "model": model,
        "reasoning_effort": reasoning,
        "permission_mode": perm,
        "account_id": account_id,
    });
    let res: ResolveModelRes =
        call_json(host, services::PROVIDERS, "resolve_model", &request).await?;
    if !res.ready || res.config.provider.is_empty() || res.config.model.is_empty() {
        return Err(HostError::new(
            "provider_not_ready",
            format!("Provider `{}` ({}) is not ready.", preset.id, preset.label),
        ));
    }
    Ok(ResolvedTarget {
        provider_id: preset.id.clone(),
        config: res.config,
    })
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
    let request = json!({
        "provider_id": spec.provider_id,
        "model": spec.model,
        "reasoning_effort": spec.reasoning_effort,
        "permission_mode": spec.permission_mode.or(parent_cfg.as_ref().and_then(|c| c.permission_mode)),
    });
    match call_json::<_, _, ResolveModelRes>(host, services::PROVIDERS, "resolve_model", &request)
        .await
    {
        Ok(res) if res.ready && !res.config.provider.is_empty() && !res.config.model.is_empty() => {
            let pid = spec
                .provider_id
                .map(str::to_owned)
                .unwrap_or_else(|| res.config.provider.clone());
            Ok(ResolvedTarget {
                provider_id: pid,
                config: res.config,
            })
        }
        Ok(_) => fallback_checkpoint_or_err(parent_cfg, spec, parent_perm, false),
        Err(error) if service_unavailable(&error) => {
            fallback_checkpoint_or_err(parent_cfg, spec, parent_perm, true)
        }
        Err(error) => Err(error),
    }
}

fn fallback_checkpoint_or_err(
    parent_cfg: Option<ModelConfig>,
    spec: TargetSpec<'_>,
    parent_perm: PermissionMode,
    allow_mock: bool,
) -> Result<ResolvedTarget, HostError> {
    if let Some(cfg) = parent_cfg {
        let same = spec
            .provider_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .is_none_or(|wanted| wanted.eq_ignore_ascii_case(&cfg.provider));
        if same {
            return Ok(inherit_raw_checkpoint(&cfg, spec, parent_perm));
        }
    }
    if allow_mock {
        let cfg = mock_model_config(
            spec.provider_id,
            spec.model,
            spec.reasoning_effort,
            spec.permission_mode.or(Some(parent_perm)),
        );
        return Ok(ResolvedTarget {
            provider_id: cfg.provider.clone(),
            config: cfg,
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
        cfg.model = model.to_owned();
    }
    if let Some(effort) = spec.reasoning_effort {
        cfg.reasoning_effort = Some(effort);
    }
    cfg.permission_mode = Some(spec.permission_mode.unwrap_or(parent_perm));
    ResolvedTarget {
        provider_id: cfg.provider.clone(),
        config: cfg,
    }
}

fn check_permission_ceiling(
    requested: Option<PermissionMode>,
    parent_perm: PermissionMode,
) -> Result<(), HostError> {
    if let Some(perm) = requested
        && perm > parent_perm
    {
        return Err(HostError::new(
            "permission_mode_exceeds_parent",
            format!(
                "Requested permission_mode `{}` exceeds parent's `{}`. Omit permission_mode to inherit or choose `{}` or narrower.",
                perm.as_str(),
                parent_perm.as_str(),
                parent_perm.as_str(),
            ),
        ));
    }
    Ok(())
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
    parent_cfg: Option<&ModelConfig>,
    same_provider: bool,
    explicit_model: Option<&str>,
) -> Result<Option<String>, HostError> {
    if let Some(wanted) = explicit_model.map(str::trim).filter(|s| !s.is_empty()) {
        if preset.models.is_empty() {
            return Ok(Some(wanted.to_owned()));
        }
        if let Some(canonical) = preset
            .models
            .iter()
            .find(|m| m.eq_ignore_ascii_case(wanted))
        {
            return Ok(Some(canonical.clone()));
        }
        let sample = preset
            .models
            .iter()
            .take(12)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        return Err(HostError::new(
            "invalid_model",
            format!(
                "Model `{wanted}` is not available on provider `{}` ({}). Sample models: {sample}. Call orchestrator_capabilities for the full list.",
                preset.id, preset.label
            ),
        ));
    }
    if same_provider
        && let Some(model) = parent_cfg
            .map(|c| c.model.trim())
            .filter(|m| !m.is_empty())
    {
        return Ok(Some(model.to_owned()));
    }
    Ok(preset.models.first().cloned())
}

fn select_reasoning(
    preset: &ProviderPreset,
    parent_cfg: Option<&ModelConfig>,
    same_provider: bool,
    model: Option<&str>,
    explicit_reasoning: Option<ReasoningEffort>,
) -> Result<Option<ReasoningEffort>, HostError> {
    if let Some(wanted) = explicit_reasoning {
        if let Some(model_id) = model
            && let Some(levels) = preset.model_reasoning_levels.get(model_id)
            && !levels.is_empty()
            && !levels.contains(&wanted)
        {
            let allowed = levels
                .iter()
                .map(|level| level.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(HostError::new(
                "invalid_reasoning_effort",
                format!(
                    "Reasoning effort `{}` is not supported by `{}` on `{}`. Supported levels: {allowed}.",
                    wanted.as_str(),
                    model_id,
                    preset.id
                ),
            ));
        }
        return Ok(Some(wanted));
    }
    if same_provider {
        return Ok(parent_cfg.and_then(|c| c.reasoning_effort));
    }
    Ok(None)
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
    let matches: Vec<&ProviderPreset> = providers
        .iter()
        .filter(|p| p.protocol == cfg.provider)
        .collect();
    if matches.len() == 1 {
        return matches.first().copied();
    }
    matches
        .into_iter()
        .find(|p| p.models.iter().any(|m| m == &cfg.model))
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
    let req = json!({ "session_id": target_session_id, "project_id": project_id });
    let _ = host.call(services::PROJECTS, "bind_session", req).await;
}

async fn parent_project_id<H: Host>(host: &H, parent_session_id: Option<&str>) -> Option<String> {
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

pub(crate) async fn bind_runtime<H: Host>(
    host: &H,
    parent_session_id: Option<&str>,
    target_session_id: &str,
    explicit_runtime_id: Option<&str>,
) -> Option<String> {
    let runtime_id = match explicit_runtime_id.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => Some(id.to_owned()),
        None => parent_runtime_id(host, parent_session_id).await,
    };
    let runtime_id = runtime_id?;
    let req = SetThreadRuntimeReq {
        session_id: target_session_id.to_owned(),
        runtime_id: runtime_id.clone(),
    };
    let _ = call_json::<_, _, Value>(host, services::RUNTIMES, "set_thread_runtime", &req).await;
    Some(runtime_id)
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

pub(crate) async fn run_session_turn<H: Host>(
    host: &H,
    session_id: &str,
    prompt: String,
    model_config: ModelConfig,
) -> Result<TurnRes, HostError> {
    let request = RunTurnReq {
        session_id: session_id.to_owned(),
        prompt,
        images: Vec::new(),
        attachments: Vec::new(),
        model_config,
        max_steps: DEFAULT_MAX_STEPS,
        step_budget: None,
        supports_vision: None,
        context_window: None,
    };
    match call_json::<_, _, TurnRes>(host, services::RUNTIMES, "run_turn", &request).await {
        Ok(turn) => Ok(turn),
        Err(error) if service_unavailable(&error) => {
            call_json(host, services::LOOP, "run_turn", &request).await
        }
        Err(error) => Err(error),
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
    let req = TurnStatusReq {
        session_id: session_id.to_owned(),
    };
    match call_json::<_, _, TurnStatusRes>(host, services::RUNTIMES, "turn_status", &req).await {
        Ok(res) => res.running,
        Err(error) if service_unavailable(&error) => {
            call_json::<_, _, TurnStatusRes>(host, services::LOOP, "turn_status", &req)
                .await
                .is_ok_and(|res| res.running)
        }
        Err(_) => false,
    }
}

pub(crate) async fn latest_summary<H: Host>(host: &H, session_id: &str) -> Option<String> {
    let req = GetEventsReq {
        session_id: session_id.to_owned(),
        after_seq: 0,
        limit: None,
    };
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
