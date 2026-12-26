use nacho_contracts::llm::{ModelConfig, PermissionMode, ReasoningEffort};
use nacho_contracts::orchestration::{
    OrchestratorCapabilitiesReq, OrchestratorCapabilitiesRes, OrchestratorModelCap,
    OrchestratorProviderCap, OrchestratorRuntimeCap, WorkspaceIsolation,
};
use nacho_contracts::providers::{KeySource, ProviderPreset, ProviderStateRes};
use nacho_contracts::runtime::{ListRuntimesRes, RuntimeReadiness};
use nacho_contracts::services;
use serde_json::Value;

use crate::host::{Host, HostError, call_json};
use crate::runtime;

const DEFAULT_MODEL_CAP: usize = 25;
const FILTERED_MODEL_CAP: usize = 50;

pub(crate) async fn orchestrator_capabilities<H: Host>(
    host: &H,
    req: OrchestratorCapabilitiesReq,
) -> Result<OrchestratorCapabilitiesRes, HostError> {
    let provider_state =
        call_json::<_, _, ProviderStateRes>(host, services::PROVIDERS, "get_state", &Value::Null)
            .await
            .ok();
    let runtimes_res =
        call_json::<_, _, ListRuntimesRes>(host, services::RUNTIMES, "list", &Value::Null)
            .await
            .ok();
    let parent_session_id = non_empty(req.session_id.as_deref());
    let parent_cfg = match parent_session_id.as_deref() {
        Some(sid) => runtime::session_model_config(host, sid).await,
        None => None,
    };
    let inherited_runtime_id = match parent_session_id.as_deref() {
        Some(sid) => runtime::parent_runtime_id(host, Some(sid)).await,
        None => None,
    }
    .or_else(|| {
        runtimes_res
            .as_ref()
            .map(|r| r.default_runtime_id.clone())
            .filter(|id| !id.is_empty())
    });
    let inherited = resolve_inherited(parent_cfg.as_ref(), provider_state.as_ref());
    let providers = build_provider_caps(
        provider_state.as_ref(),
        req.provider_id.as_deref(),
        req.search.as_deref(),
    );
    let runtimes = build_runtime_caps(runtimes_res.as_ref());
    let isolation_modes = isolation_modes_for(inherited_runtime_id.as_deref());
    Ok(OrchestratorCapabilitiesRes {
        parent_session_id,
        inherited_provider_id: inherited.provider_id,
        inherited_model: inherited.model,
        inherited_reasoning_effort: inherited.reasoning_effort,
        inherited_permission_mode: inherited.permission_mode,
        inherited_runtime_id,
        providers,
        runtimes,
        isolation_modes,
    })
}

fn isolation_modes_for(runtime_id: Option<&str>) -> Vec<WorkspaceIsolation> {
    let non_local = runtime_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .is_some_and(|id| id != "local");
    if non_local {
        vec![WorkspaceIsolation::Shared, WorkspaceIsolation::Sandbox]
    } else {
        vec![WorkspaceIsolation::Shared, WorkspaceIsolation::Worktree]
    }
}

struct InheritedTarget {
    provider_id: Option<String>,
    model: Option<String>,
    reasoning_effort: Option<ReasoningEffort>,
    permission_mode: PermissionMode,
}

fn resolve_inherited(
    parent_cfg: Option<&ModelConfig>,
    state: Option<&ProviderStateRes>,
) -> InheritedTarget {
    if let Some(cfg) = parent_cfg {
        let provider_id = state
            .and_then(|s| runtime::find_preset_for_config(&s.providers, cfg))
            .map(|preset| preset.id.clone())
            .or_else(|| non_empty(Some(cfg.provider.as_str())));
        let permission_mode = cfg
            .permission_mode
            .or_else(|| state.map(|s| s.active_permission_mode))
            .unwrap_or_default();
        return InheritedTarget {
            provider_id,
            model: non_empty(Some(cfg.model.as_str())),
            reasoning_effort: cfg.reasoning_effort,
            permission_mode,
        };
    }
    match state {
        Some(s) => InheritedTarget {
            provider_id: non_empty(Some(s.active_provider_id.as_str())),
            model: non_empty(Some(s.active_model.as_str())),
            reasoning_effort: s.active_reasoning_effort,
            permission_mode: s.active_permission_mode,
        },
        None => InheritedTarget {
            provider_id: None,
            model: None,
            reasoning_effort: None,
            permission_mode: PermissionMode::default(),
        },
    }
}

fn build_provider_caps(
    state: Option<&ProviderStateRes>,
    provider_filter: Option<&str>,
    search: Option<&str>,
) -> Vec<OrchestratorProviderCap> {
    let Some(state) = state else {
        return Vec::new();
    };
    let needle = non_empty(search).map(|s| s.to_ascii_lowercase());
    let target = non_empty(provider_filter).map(|s| s.to_ascii_lowercase());
    let limit = if needle.is_some() || target.is_some() {
        FILTERED_MODEL_CAP
    } else {
        DEFAULT_MODEL_CAP
    };
    let mut caps: Vec<OrchestratorProviderCap> = state
        .providers
        .iter()
        .filter(|preset| matches_provider_filter(preset, target.as_deref()))
        .map(|preset| preset_to_cap(preset, needle.as_deref(), limit))
        .collect();
    caps.sort_by(|a, b| b.ready.cmp(&a.ready).then_with(|| a.provider_id.cmp(&b.provider_id)));
    caps
}

fn matches_provider_filter(preset: &ProviderPreset, filter: Option<&str>) -> bool {
    let Some(filter) = filter else {
        return true;
    };
    preset.id.to_ascii_lowercase() == filter
        || preset.protocol.to_ascii_lowercase() == filter
        || preset.label.to_ascii_lowercase() == filter
}

fn preset_to_cap(
    preset: &ProviderPreset,
    search: Option<&str>,
    limit: usize,
) -> OrchestratorProviderCap {
    let ready = preset.key_source != KeySource::Missing;
    let provider_matches = search.is_none_or(|needle| {
        preset.id.to_ascii_lowercase().contains(needle)
            || preset.label.to_ascii_lowercase().contains(needle)
            || preset.protocol.to_ascii_lowercase().contains(needle)
    });
    let matched: Vec<OrchestratorModelCap> = preset
        .models
        .iter()
        .filter_map(|model_id| {
            let label = preset
                .model_labels
                .get(model_id)
                .cloned()
                .unwrap_or_else(|| model_id.clone());
            if !provider_matches
                && let Some(needle) = search
                && !model_id.to_ascii_lowercase().contains(needle)
                && !label.to_ascii_lowercase().contains(needle)
            {
                return None;
            }
            let reasoning_levels = preset
                .model_reasoning_levels
                .get(model_id)
                .cloned()
                .unwrap_or_default();
            Some(OrchestratorModelCap {
                id: model_id.clone(),
                label,
                reasoning_levels,
            })
        })
        .collect();
    let total = matched.len();
    let models: Vec<OrchestratorModelCap> = matched.into_iter().take(limit).collect();
    let omitted_models = total.saturating_sub(models.len());
    let permission_modes = if preset.supported_permission_modes.is_empty() {
        PermissionMode::ALL.to_vec()
    } else {
        preset.supported_permission_modes.clone()
    };
    OrchestratorProviderCap {
        provider_id: preset.id.clone(),
        label: preset.label.clone(),
        protocol: preset.protocol.clone(),
        ready,
        models,
        omitted_models,
        permission_modes,
    }
}

fn build_runtime_caps(res: Option<&ListRuntimesRes>) -> Vec<OrchestratorRuntimeCap> {
    let Some(res) = res else {
        return Vec::new();
    };
    res.runtimes
        .iter()
        .filter(|rt| rt.enabled)
        .map(|rt| OrchestratorRuntimeCap {
            id: rt.id.clone(),
            label: rt.label.clone(),
            status: readiness_label(rt.readiness).to_owned(),
        })
        .collect()
}

fn readiness_label(readiness: RuntimeReadiness) -> &'static str {
    match readiness {
        RuntimeReadiness::Ready => "ready",
        RuntimeReadiness::NeedsAuth => "needs_auth",
        RuntimeReadiness::SettingUp => "setting_up",
        RuntimeReadiness::Error => "error",
    }
}

fn non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}
