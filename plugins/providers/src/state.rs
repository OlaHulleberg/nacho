use std::collections::BTreeMap;

use nacho_contracts::providers::{KeySource, ProviderPreset, ProviderStateRes};

use crate::host::{Host, HostError};
use crate::kernel;
use crate::presets;
use crate::store::{self, ActiveChoice, ProviderConfig};

pub(crate) struct LoadedState {
    pub presets: Vec<ProviderPreset>,
    pub configs: BTreeMap<String, ProviderConfig>,
    pub active: ActiveChoice,
}

pub(crate) async fn load<H: Host>(host: &H) -> Result<LoadedState, HostError> {
    let registered = kernel::visible(host, store::list_presets(host).await?).await;
    let stored_active = store::load_active(host).await?;
    let mut configs = BTreeMap::new();
    let mut presets = Vec::new();
    for registered in registered {
        let config = store::load_config(host, &registered.id).await?;
        configs.insert(registered.id.clone(), config.clone().unwrap_or_default());
        presets.push(presets::respond(&registered, config.as_ref()));
    }
    let active = choose_active(stored_active.as_ref(), &presets);
    Ok(LoadedState {
        presets,
        configs,
        active,
    })
}

fn choose_active(stored: Option<&ActiveChoice>, presets: &[ProviderPreset]) -> ActiveChoice {
    if let Some(choice) = stored.filter(|choice| !choice.provider_id.is_empty())
        && let Some(preset) = presets
            .iter()
            .find(|preset| preset.id == choice.provider_id)
    {
        return choice_for(preset, Some(&choice.model));
    }
    let preset = presets
        .iter()
        .find(|preset| preset.key_source != KeySource::Missing)
        .or_else(|| presets.first());
    preset
        .map(|preset| choice_for(preset, None))
        .unwrap_or_default()
}

fn choice_for(preset: &ProviderPreset, requested: Option<&str>) -> ActiveChoice {
    let model = requested
        .and_then(|model| presets::non_empty(Some(model)))
        .or_else(|| preset.models.first().cloned())
        .unwrap_or_default();
    ActiveChoice {
        provider_id: preset.id.clone(),
        model,
    }
}

pub(crate) fn build(loaded: &LoadedState) -> ProviderStateRes {
    let mut providers = loaded.presets.clone();
    let active_model = active_model(loaded);
    ensure_active_model(&mut providers, &loaded.active.provider_id, &active_model);
    let ready = providers
        .iter()
        .find(|preset| preset.id == loaded.active.provider_id)
        .map(|preset| preset.key_source != KeySource::Missing && !active_model.is_empty())
        .unwrap_or(false);
    ProviderStateRes {
        providers,
        active_provider_id: loaded.active.provider_id.clone(),
        active_model,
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