use std::collections::BTreeMap;

use nacho_contracts::providers::{KeySource, ProviderPreset, ProviderStateRes};

use crate::host::{Host, HostError};
use crate::kernel;
use crate::models_dev::{self, ModelsDevCatalog};
use crate::presets;
use crate::reasoning;
use crate::store::{self, ActiveChoice, ProviderConfig};
use crate::vision;

pub(crate) struct LoadedState {
    pub registered: BTreeMap<String, ProviderPreset>,
    pub presets: Vec<ProviderPreset>,
    pub configs: BTreeMap<String, ProviderConfig>,
    pub models_dev: ModelsDevCatalog,
    pub active: ActiveChoice,
}

pub(crate) async fn load<H: Host>(host: &H) -> Result<LoadedState, HostError> {
    let visible = kernel::visible(host, store::list_presets(host).await?).await;
    let stored_active = store::load_active(host).await?;
    let mut registered = BTreeMap::new();
    let mut configs = BTreeMap::new();
    let mut presets = Vec::new();
    for entry in visible {
        let config = store::load_config(host, &entry.id).await?;
        configs.insert(entry.id.clone(), config.clone().unwrap_or_default());
        presets.push(presets::respond(&entry, config.as_ref()));
        registered.insert(entry.id.clone(), entry);
    }
    let models_dev = if presets.iter().any(is_connected) {
        models_dev::ensure_catalog(host, &presets, &configs, false).await
    } else {
        models_dev::load_cached(host).await
    };
    let active = choose_active(stored_active.as_ref(), &presets);
    Ok(LoadedState {
        registered,
        presets,
        configs,
        models_dev,
        active,
    })
}

fn choose_active(stored: Option<&ActiveChoice>, presets: &[ProviderPreset]) -> ActiveChoice {
    let reasoning = stored.and_then(|choice| choice.reasoning_effort);
    if let Some(choice) = stored.filter(|choice| !choice.provider_id.is_empty())
        && let Some(preset) = presets
            .iter()
            .find(|preset| preset.id == choice.provider_id && is_connected(preset))
    {
        return choice_for(preset, Some(&choice.model), reasoning);
    }
    presets
        .iter()
        .find(|preset| is_connected(preset))
        .map(|preset| choice_for(preset, None, reasoning))
        .unwrap_or(ActiveChoice {
            provider_id: String::new(),
            model: String::new(),
            reasoning_effort: reasoning,
        })
}

fn is_connected(preset: &ProviderPreset) -> bool {
    preset.key_source != KeySource::Missing
}

fn choice_for(
    preset: &ProviderPreset,
    requested: Option<&str>,
    reasoning_effort: Option<nacho_contracts::llm::ReasoningEffort>,
) -> ActiveChoice {
    let model = requested
        .and_then(|model| presets::non_empty(Some(model)))
        .or_else(|| preset.models.first().cloned())
        .unwrap_or_default();
    ActiveChoice {
        provider_id: preset.id.clone(),
        model,
        reasoning_effort,
    }
}

pub(crate) fn build(loaded: &LoadedState) -> ProviderStateRes {
    let mut providers = loaded.presets.clone();
    let active_model = active_model(loaded);
    ensure_active_model(&mut providers, &loaded.active.provider_id, &active_model);
    let active_preset = providers
        .iter()
        .find(|preset| preset.id == loaded.active.provider_id);
    let ready = active_preset
        .map(|preset| is_connected(preset) && !active_model.is_empty())
        .unwrap_or(false);
    let active_reasoning_levels = if ready {
        active_preset
            .map(|preset| {
                let cfg = loaded.configs.get(&preset.id);
                reasoning::levels_for(preset, cfg, &active_model)
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let active_reasoning_effort =
        reasoning::clamp(loaded.active.reasoning_effort, &active_reasoning_levels);
    let active_supports_vision = ready
        && active_preset.is_some_and(|preset| {
            let cfg = loaded.configs.get(&preset.id);
            vision::supports_vision(preset, cfg, &loaded.models_dev, &active_model)
        });
    ProviderStateRes {
        providers,
        active_provider_id: loaded.active.provider_id.clone(),
        active_model,
        active_reasoning_effort,
        active_reasoning_levels,
        active_supports_vision,
        ready,
    }
}

fn active_model(loaded: &LoadedState) -> String {
    if let Some(model) = presets::non_empty(Some(loaded.active.model.as_str())) {
        return model;
    }
    loaded
        .presets
        .iter()
        .find(|preset| preset.id == loaded.active.provider_id)
        .map(presets::first_model)
        .unwrap_or_default()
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

pub(crate) fn find<'a>(
    loaded: &'a LoadedState,
    provider_id: &str,
) -> Option<&'a ProviderPreset> {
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