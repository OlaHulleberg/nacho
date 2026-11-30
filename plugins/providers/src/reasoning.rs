use nacho_contracts::llm::ReasoningEffort;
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
