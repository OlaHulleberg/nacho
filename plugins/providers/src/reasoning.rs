use nacho_contracts::llm::ReasoningEffort;
use nacho_contracts::providers::ProviderPreset;

use crate::store::ProviderConfig;

const ALL: [ReasoningEffort; 5] = [
    ReasoningEffort::Off,
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
    ReasoningEffort::Extra,
];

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

const ALWAYS_ON_EXTRA: [ReasoningEffort; 4] = [
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
    ReasoningEffort::Extra,
];

pub(crate) fn levels_for(
    preset: &ProviderPreset,
    config: Option<&ProviderConfig>,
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
    infer_levels(trimmed)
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

pub(crate) fn infer_levels(model: &str) -> Vec<ReasoningEffort> {
    let base = model.rsplit('/').next().unwrap_or(model).to_ascii_lowercase();
    if let Some(levels) = infer_anthropic_openai(&base) {
        return levels;
    }
    if let Some(levels) = infer_gemini(&base) {
        return levels;
    }
    infer_open_weights(&base)
}

fn infer_anthropic_openai(base: &str) -> Option<Vec<ReasoningEffort>> {
    if base.starts_with("claude-") {
        let thinking = base.contains("3-7")
            || base.contains("3.7")
            || base.contains("-4")
            || base.contains("4-")
            || base.contains("4.");
        return Some(if thinking { ALL.to_vec() } else { Vec::new() });
    }
    if base.starts_with("gpt-5") {
        return Some(ALL.to_vec());
    }
    if base.starts_with("o1") || base.starts_with("o3") || base.starts_with("o4") {
        return Some(STANDARD.to_vec());
    }
    if base.starts_with("gpt-4") || base.starts_with("gpt-3") || base.starts_with("chatgpt-") {
        return Some(Vec::new());
    }
    None
}

fn infer_gemini(base: &str) -> Option<Vec<ReasoningEffort>> {
    if !base.starts_with("gemini-") {
        return None;
    }
    if base.starts_with("gemini-2.5-pro") {
        return Some(ALWAYS_ON_EXTRA.to_vec());
    }
    if base.starts_with("gemini-2.5-flash")
        || base.starts_with("gemini-3")
        || base.starts_with("gemini-4")
    {
        return Some(ALL.to_vec());
    }
    if base.contains("thinking") {
        return Some(STANDARD.to_vec());
    }
    Some(Vec::new())
}

fn infer_open_weights(base: &str) -> Vec<ReasoningEffort> {
    if base.starts_with("deepseek-r1")
        || base.starts_with("deepseek-reasoner")
        || base.starts_with("qwq")
        || base.starts_with("grok-3-mini")
    {
        return STANDARD.to_vec();
    }
    let hybrid = base == "auto"
        || base.starts_with("deepseek-v3.2")
        || base.starts_with("deepseek-v4")
        || base.starts_with("qwen3")
        || base.starts_with("glm-4.5")
        || base.starts_with("glm-4.6")
        || base.starts_with("glm-4.7")
        || base.starts_with("glm-5")
        || base.starts_with("kimi-k2")
        || base.starts_with("minimax-m2")
        || base.starts_with("grok-4");
    if hybrid {
        STANDARD_WITH_OFF.to_vec()
    } else {
        Vec::new()
    }
}
