use nacho_contracts::llm::{ReasoningEffort, ReasoningOption};
use nacho_contracts::providers::ProviderPreset;

use crate::store::ProviderConfig;

const STANDARD_WITH_OFF: [ReasoningEffort; 4] = [
    ReasoningEffort::Off,
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
];

const STANDARD: [ReasoningEffort; 3] = [
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
];

pub(crate) fn levels_for(
    preset: &ProviderPreset,
    config: Option<&ProviderConfig>,
    catalog_reasoning: Option<bool>,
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
    if let Some(levels) = preset.model_reasoning_levels.get(trimmed) {
        return levels.clone();
    }
    if let Some(supported) = catalog_reasoning {
        return if supported {
            STANDARD_WITH_OFF.to_vec()
        } else {
            Vec::new()
        };
    }
    infer_generic_levels(trimmed)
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

fn infer_generic_levels(model: &str) -> Vec<ReasoningEffort> {
    let base = model.rsplit('/').next().unwrap_or(model).to_ascii_lowercase();
    if base.contains("thinking") || base.contains("reasoner") {
        return STANDARD.to_vec();
    }
    if base == "auto" {
        return STANDARD_WITH_OFF.to_vec();
    }
    Vec::new()
}
