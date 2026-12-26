use std::collections::BTreeMap;

use nacho_contracts::llm::{PermissionMode, ReasoningEffort, ReasoningOption};
use nacho_contracts::model_catalog::{CatalogLookupReq, CatalogLookupRes, ModelCapabilities};
use nacho_contracts::providers::{KeySource, ProviderPreset, ProviderStateRes};
use nacho_contracts::services;

use crate::host::{Host, HostError, call_json, join2};
use crate::kernel;
use crate::presets;
use crate::reasoning;
use crate::store::{self, ActiveChoice, ProviderConfig};
use crate::vision;

pub(crate) struct LoadedState {
    pub registered: BTreeMap<String, ProviderPreset>,
    pub presets: Vec<ProviderPreset>,
    pub configs: BTreeMap<String, ProviderConfig>,
    pub accounts: BTreeMap<String, BTreeMap<String, ProviderConfig>>,
    pub active_caps: Option<ModelCapabilities>,
    pub active: ActiveChoice,
    active_account: Option<ProviderConfig>,
}

impl LoadedState {
    pub(crate) fn active_config(&self) -> Option<&ProviderConfig> {
        if self.active.account_id.is_some() {
            self.active_account.as_ref()
        } else {
            self.configs.get(&self.active.provider_id)
        }
    }
}

struct AccountLookup<'a> {
    registered: &'a BTreeMap<String, ProviderPreset>,
    configs: &'a BTreeMap<String, ProviderConfig>,
    accounts: &'a BTreeMap<String, BTreeMap<String, ProviderConfig>>,
}

impl AccountLookup<'_> {
    fn select(
        &self,
        provider_id: &str,
        selected_account: Option<&str>,
    ) -> Result<Option<String>, Vec<String>> {
        if let Some(account) = selected_account {
            return Ok(Some(account.to_owned()));
        }
        let preset = self.registered.get(provider_id);
        let default_connected = preset.is_some_and(|preset| {
            presets::key_source(preset, self.configs.get(provider_id)) != KeySource::Missing
        });
        if default_connected {
            return Ok(None);
        }
        let connected = connected_named(preset, self.accounts.get(provider_id));
        if connected.len() > 1 {
            return Err(connected);
        }
        Ok(connected.into_iter().next())
    }
}

pub(crate) fn resolve_account_choice(
    loaded: &LoadedState,
    provider_id: &str,
) -> Result<Option<String>, Vec<String>> {
    let lookup = AccountLookup {
        registered: &loaded.registered,
        configs: &loaded.configs,
        accounts: &loaded.accounts,
    };
    let selected = loaded
        .active
        .account_id
        .as_deref()
        .filter(|_| loaded.active.provider_id == provider_id);
    lookup.select(provider_id, selected)
}

pub(crate) async fn load<H: Host>(host: &H) -> Result<LoadedState, HostError> {
    let ((raw_presets, keys), all) = join2(
        join2(store::list_presets(host), kernel::active_keys(host)),
        store::load_all(host),
    )
    .await;
    let visible = kernel::filter_visible(raw_presets?, keys.as_ref());
    let (stored_active, mut raw_configs, mut raw_accounts) = all?;
    let mut registered = BTreeMap::new();
    let mut configs = BTreeMap::new();
    let mut accounts = BTreeMap::new();
    let mut ids = Vec::with_capacity(visible.len());
    for entry in visible {
        let id = entry.id.clone();
        ids.push(id.clone());
        configs.insert(id.clone(), raw_configs.remove(&id).unwrap_or_default());
        accounts.insert(id.clone(), raw_accounts.remove(&id).unwrap_or_default());
        registered.insert(id, entry);
    }
    let lookup = AccountLookup {
        registered: &registered,
        configs: &configs,
        accounts: &accounts,
    };
    let active = choose_active(stored_active.as_ref(), &lookup);
    let mut presets = Vec::with_capacity(ids.len());
    for id in &ids {
        if let Some(entry) = registered.get(id) {
            let config = row_config(&lookup, id, &active);
            presets.push(presets::respond(entry, config.as_ref()));
        }
    }
    let active_account = active.account_id.as_ref().and_then(|account| {
        accounts
            .get(&active.provider_id)
            .and_then(|provider_accounts| provider_accounts.get(account))
            .cloned()
    });
    let mut loaded = LoadedState {
        registered,
        presets,
        configs,
        accounts,
        active_caps: None,
        active,
        active_account,
    };
    loaded.active_caps = lookup_active_caps(host, &loaded).await;
    Ok(loaded)
}

pub(crate) async fn lookup_catalog_caps<H: Host>(
    host: &H,
    provider_id: &str,
    model: &str,
    base_url: Option<String>,
) -> Option<ModelCapabilities> {
    if provider_id.trim().is_empty() || model.trim().is_empty() {
        return None;
    }
    let req = CatalogLookupReq {
        provider_id: provider_id.to_owned(),
        model: model.to_owned(),
        base_url,
    };
    call_json::<_, _, CatalogLookupRes>(host, services::MODEL_CATALOG, "lookup", &req)
        .await
        .ok()
        .and_then(|res| res.capabilities)
}

async fn lookup_active_caps<H: Host>(host: &H, loaded: &LoadedState) -> Option<ModelCapabilities> {
    let preset = loaded.registered.get(&loaded.active.provider_id)?;
    let base_url = loaded
        .active_config()
        .and_then(|cfg| presets::non_empty(cfg.base_url.as_deref()))
        .or_else(|| presets::non_empty(Some(preset.default_base_url.as_str())));
    lookup_catalog_caps(host, &preset.id, &loaded.active.model, base_url).await
}

#[derive(Clone)]
struct ChosenReasoning {
    effort: Option<ReasoningEffort>,
    value: Option<String>,
}

fn choose_active(stored: Option<&ActiveChoice>, lookup: &AccountLookup<'_>) -> ActiveChoice {
    let reasoning = ChosenReasoning {
        effort: stored.and_then(|choice| choice.reasoning_effort),
        value: stored.and_then(|choice| choice.reasoning_effort_value.clone()),
    };
    let perm_mode = stored.map_or(PermissionMode::FullAccess, |choice| choice.permission_mode);
    if let Some(choice) = stored.filter(|choice| !choice.provider_id.is_empty())
        && let Ok(account_id) = lookup.select(&choice.provider_id, choice.account_id.as_deref())
        && let Some(preset) = respond_account(lookup, &choice.provider_id, account_id.as_deref())
        && is_connected(&preset)
    {
        let mut active = choice_for(
            &preset,
            Some(&choice.model),
            account_id,
            reasoning,
            perm_mode,
        );
        active.service_tier = supported_tier(&preset, &active.model, choice.service_tier.as_ref());
        return active;
    }
    for provider_id in lookup.registered.keys() {
        let Ok(account_id) = lookup.select(provider_id, None) else {
            continue;
        };
        let Some(preset) = respond_account(lookup, provider_id, account_id.as_deref()) else {
            continue;
        };
        if is_connected(&preset) {
            return choice_for(&preset, None, account_id, reasoning.clone(), perm_mode);
        }
    }
    ActiveChoice {
        provider_id: String::new(),
        model: String::new(),
        account_id: None,
        reasoning_effort: reasoning.effort,
        reasoning_effort_value: reasoning.value,
        service_tier: None,
        permission_mode: perm_mode,
    }
}

fn respond_account(
    lookup: &AccountLookup<'_>,
    provider_id: &str,
    account_id: Option<&str>,
) -> Option<ProviderPreset> {
    let entry = lookup.registered.get(provider_id)?;
    let config = match account_id {
        Some(account) => lookup
            .accounts
            .get(provider_id)
            .and_then(|provider_accounts| provider_accounts.get(account)),
        None => lookup.configs.get(provider_id),
    };
    Some(presets::respond(entry, config))
}

fn row_config(
    lookup: &AccountLookup<'_>,
    provider_id: &str,
    active: &ActiveChoice,
) -> Option<ProviderConfig> {
    let preset = lookup.registered.get(provider_id)?;
    let default_config = lookup.configs.get(provider_id);
    if default_config
        .is_some_and(|config| presets::key_source(preset, Some(config)) != KeySource::Missing)
    {
        return default_config.cloned();
    }
    let selected = active
        .account_id
        .as_deref()
        .filter(|_| active.provider_id == provider_id);
    match lookup.select(provider_id, selected) {
        Ok(Some(account)) => lookup
            .accounts
            .get(provider_id)
            .and_then(|provider_accounts| provider_accounts.get(&account))
            .cloned(),
        _ => default_config.cloned(),
    }
}

fn connected_named(
    preset: Option<&ProviderPreset>,
    accounts: Option<&BTreeMap<String, ProviderConfig>>,
) -> Vec<String> {
    let Some(preset) = preset else {
        return Vec::new();
    };
    accounts
        .into_iter()
        .flat_map(|provider_accounts| provider_accounts.iter())
        .filter(|(_, config)| presets::key_source(preset, Some(config)) != KeySource::Missing)
        .map(|(id, _)| id.clone())
        .collect()
}

fn is_connected(preset: &ProviderPreset) -> bool {
    preset.key_source != KeySource::Missing
}

fn choice_for(
    preset: &ProviderPreset,
    requested: Option<&str>,
    account_id: Option<String>,
    reasoning: ChosenReasoning,
    permission_mode: PermissionMode,
) -> ActiveChoice {
    let model = requested
        .and_then(|model| presets::non_empty(Some(model)))
        .or_else(|| preset.models.first().cloned())
        .unwrap_or_default();
    ActiveChoice {
        provider_id: preset.id.clone(),
        model,
        account_id,
        reasoning_effort: reasoning.effort,
        reasoning_effort_value: reasoning.value,
        service_tier: None,
        permission_mode,
    }
}

pub(crate) fn supported_tier(
    preset: &ProviderPreset,
    model: &str,
    requested: Option<&String>,
) -> Option<String> {
    let tiers = preset.model_service_tiers.get(model)?;
    requested
        .filter(|id| tiers.iter().any(|tier| tier.id == id.as_str()))
        .cloned()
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

pub(crate) fn supports_audio(
    preset: &ProviderPreset,
    config: Option<&ProviderConfig>,
    catalog: Option<&ModelCapabilities>,
    model: &str,
) -> Option<bool> {
    config.and_then(|cfg| cfg.fetched_audio.get(model))
        .or_else(|| preset.model_audio.get(model))
        .copied()
        .or_else(|| catalog.and_then(|caps| caps.supports_audio))
}

pub(crate) fn build(loaded: &LoadedState) -> ProviderStateRes {
    let mut providers = loaded.presets.clone();
    let active_model = active_model(loaded);
    let cfg = loaded.active_config();
    if loaded.active.account_id.is_none() {
        ensure_active_model(&mut providers, &loaded.active.provider_id, &active_model);
    }
    let active_preset = loaded.registered.get(&loaded.active.provider_id);
    let ready = active_preset.is_some_and(|preset| {
        presets::key_source(preset, cfg) != KeySource::Missing && !active_model.is_empty()
    });
    let active_reasoning_levels = if ready {
        active_preset
            .map(|preset| reasoning::levels_for(preset, cfg, &active_model))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let active_reasoning_options = if ready {
        active_preset
            .map(|preset| {
                reasoning::options_for_case_insensitive(preset, cfg, &active_model)
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let active_reasoning_effort =
        reasoning::clamp(loaded.active.reasoning_effort, &active_reasoning_levels);
    let active_reasoning_effort_value = selected_option_value(
        &active_reasoning_options,
        loaded.active.reasoning_effort_value.as_deref(),
        active_reasoning_effort,
    );
    let active_permission_modes = supported_permission_modes(active_preset);
    let active_permission_mode =
        clamp_permission_mode(loaded.active.permission_mode, &active_permission_modes);
    let catalog_vision = loaded.active_caps.as_ref().and_then(|caps| caps.vision);
    let active_supports_vision = ready
        && active_preset.is_some_and(|preset| {
            vision::supports_vision(preset, cfg, catalog_vision, &active_model)
        });
    ProviderStateRes {
        providers,
        active_provider_id: loaded.active.provider_id.clone(),
        active_supports_audio: active_preset.filter(|_| ready).and_then(|preset| {
            supports_audio(preset, cfg, loaded.active_caps.as_ref(), &active_model)
        }),
        active_model,
        active_account_id: loaded.active.account_id.clone(),
        active_reasoning_effort,
        active_reasoning_effort_value,
        active_service_tier: loaded.active.service_tier.clone(),
        active_reasoning_levels,
        active_reasoning_options,
        active_permission_mode,
        active_permission_modes,
        active_supports_vision,
        ready,
    }
}

pub(crate) fn supported_permission_modes(preset: Option<&ProviderPreset>) -> Vec<PermissionMode> {
    match preset {
        Some(p) if !p.supported_permission_modes.is_empty() => {
            p.supported_permission_modes.clone()
        }
        _ => PermissionMode::ALL.to_vec(),
    }
}

pub(crate) fn clamp_permission_mode(
    requested: PermissionMode,
    supported: &[PermissionMode],
) -> PermissionMode {
    if supported.is_empty() || supported.contains(&requested) {
        return requested;
    }
    supported.first().copied().unwrap_or(PermissionMode::Supervised)
}

fn active_model(loaded: &LoadedState) -> String {
    if let Some(model) = presets::non_empty(Some(&loaded.active.model)) {
        return model;
    }
    if loaded.active.account_id.is_none() {
        return find(loaded, &loaded.active.provider_id)
            .map(presets::first_model)
            .unwrap_or_default();
    }
    loaded.active.model.clone()
}

fn ensure_active_model(providers: &mut [ProviderPreset], provider_id: &str, model: &str) {
    if model.is_empty() {
        return;
    }
    if let Some(preset) = providers.iter_mut().find(|preset| preset.id == provider_id)
        && is_connected(preset)
        && !preset.models.iter().any(|known| known == model)
    {
        preset.models.push(model.to_owned());
    }
}

pub(crate) fn find<'a>(loaded: &'a LoadedState, provider_id: &str) -> Option<&'a ProviderPreset> {
    loaded
        .presets
        .iter()
        .find(|preset| preset.id == provider_id)
}

pub(crate) fn find_registered<'a>(
    loaded: &'a LoadedState,
    provider_id: &str,
) -> Option<&'a ProviderPreset> {
    loaded.registered.get(provider_id)
}
