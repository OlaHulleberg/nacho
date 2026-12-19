use nacho_contracts::llm::{ReasoningEffort, ReasoningOption};
use nacho_contracts::providers::ProviderPreset;

use crate::store::ProviderConfig;

pub(crate) fn levels_for(
    preset: &ProviderPreset,
    config: Option<&ProviderConfig>,
    model: &str,
) -> Vec<ReasoningEffort> {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let native_options = config
        .and_then(|cfg| cfg.fetched_reasoning_options.get(trimmed))
        .or_else(|| preset.model_reasoning_options.get(trimmed));
    if let Some(options) = native_options {
        return native_levels(options);
    }
    if let Some(levels) = config.and_then(|cfg| cfg.fetched_reasoning.get(trimmed)) {
        return levels.clone();
    }
    preset
        .model_reasoning_levels
        .get(trimmed)
        .cloned()
        .unwrap_or_default()
}

fn native_levels(options: &[ReasoningOption]) -> Vec<ReasoningEffort> {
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

pub(crate) fn options_for(
    preset: &ProviderPreset,
    config: Option<&ProviderConfig>,
    model: &str,
) -> Vec<ReasoningOption> {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if let Some(options) = config.and_then(|cfg| cfg.fetched_reasoning_options.get(trimmed)) {
        return options.clone();
    }
    preset
        .model_reasoning_options
        .get(trimmed)
        .cloned()
        .unwrap_or_default()
}

pub(crate) fn options_for_case_insensitive(
    preset: &ProviderPreset,
    config: Option<&ProviderConfig>,
    model: &str,
) -> Vec<ReasoningOption> {
    let exact = options_for(preset, config, model);
    if !exact.is_empty() {
        return exact;
    }
    let trimmed = model.trim();
    if let Some(options) = config.and_then(|cfg| {
        cfg.fetched_reasoning_options
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(trimmed))
            .map(|(_, options)| options.clone())
    }) {
        return options;
    }
    preset
        .model_reasoning_options
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(trimmed))
        .map(|(_, options)| options.clone())
        .unwrap_or_default()
}

pub(crate) fn clamp(
    selected: Option<ReasoningEffort>,
    supported: &[ReasoningEffort],
) -> Option<ReasoningEffort> {
    let effort = selected?;
    if supported.contains(&effort) {
        return Some(effort);
    }
    match effort {
        ReasoningEffort::Extra if supported.contains(&ReasoningEffort::High) => {
            Some(ReasoningEffort::High)
        }
        _ => None,
    }
}
