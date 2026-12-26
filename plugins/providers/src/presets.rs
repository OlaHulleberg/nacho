use nacho_contracts::providers::{KeySource, ProviderPreset};

use crate::store::ProviderConfig;

pub(crate) fn respond(
    registered: &ProviderPreset,
    config: Option<&ProviderConfig>,
) -> ProviderPreset {
    let mut preset = registered.clone();
    preset.models = models(registered, config);
    if let Some(cfg) = config {
        for (k, v) in &cfg.fetched_labels {
            preset.model_labels.insert(k.clone(), v.clone());
        }
        for (k, v) in &cfg.fetched_reasoning {
            preset.model_reasoning_levels.insert(k.clone(), v.clone());
        }
        for (k, v) in &cfg.fetched_reasoning_options {
            preset.model_reasoning_options.insert(k.clone(), v.clone());
        }
        preset.model_audio.extend(cfg.fetched_audio.clone());
        if !cfg.fetched_models.is_empty() {
            preset.model_service_tiers.clone_from(&cfg.fetched_service_tiers);
        }
        for (k, v) in &cfg.fetched_vision {
            preset.model_vision.insert(k.clone(), *v);
        }
    }
    preset.key_source = key_source(registered, config);
    preset.base_url_override = config.and_then(|config| non_empty(config.base_url.as_deref()));
    preset.fast_text_ready = preset.key_source != KeySource::Missing
        && (registered.fast_text_ready || !registered.default_base_url.trim().is_empty());
    preset.masked_key = masked(registered, config);
    preset
}

pub(crate) fn models(
    registered: &ProviderPreset,
    config: Option<&ProviderConfig>,
) -> Vec<String> {
    if key_source(registered, config) == KeySource::Missing {
        return Vec::new();
    }
    let mut models = match config {
        Some(cfg) if !cfg.fetched_models.is_empty() => cfg.fetched_models.clone(),
        _ => registered.models.clone(),
    };
    if let Some(custom) = config.and_then(|config| non_empty(config.custom_model.as_deref())) {
        push_unique(&mut models, custom);
    }
    models
}

fn push_unique(models: &mut Vec<String>, candidate: String) {
    if !candidate.is_empty() && !models.iter().any(|known| known == &candidate) {
        models.push(candidate);
    }
}

pub(crate) fn first_model(registered: &ProviderPreset) -> String {
    registered.models.first().cloned().unwrap_or_default()
}

pub(crate) fn key_source(
    registered: &ProviderPreset,
    config: Option<&ProviderConfig>,
) -> KeySource {
    if stored_key(config).is_some() {
        return KeySource::Stored;
    }
    if registered.requires_key {
        return KeySource::Missing;
    }
    if config.is_some_and(|cfg| cfg.connected) {
        KeySource::NotRequired
    } else {
        registered.key_source
    }
}

fn masked(
    registered: &ProviderPreset,
    config: Option<&ProviderConfig>,
) -> Option<String> {
    match key_source(registered, config) {
        KeySource::Stored => stored_key(config).map(mask),
        _ => None,
    }
}

pub(crate) fn stored_key(config: Option<&ProviderConfig>) -> Option<&str> {
    config
        .and_then(|config| config.api_key.as_deref())
        .map(str::trim)
        .filter(|key| !key.is_empty())
}

pub(crate) fn mask(key: &str) -> String {
    let chars: Vec<char> = key.trim().chars().collect();
    if chars.len() <= 7 {
        return "••••".to_owned();
    }
    let prefix: String = chars[..3].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}••••{suffix}")
}

pub(crate) fn non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}