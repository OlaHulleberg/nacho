use std::collections::BTreeMap;

use nacho_contracts::llm::ReasoningEffort;
use nacho_contracts::providers::{KeySource, ProviderPreset};

use crate::manifest::{ID, SERVICE};

const ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><path d="M14.2 4h2.5L22 20h-2.6L14.2 4ZM7.1 4h2.7L15 20h-2.6l-1.1-3.5H5.7L4.6 20H2L7.1 4Zm-.7 10.3h4.1L8.4 7.7l-2 6.6Z"/></svg>"#;

const ALL_EFFORTS: [ReasoningEffort; 5] = [
    ReasoningEffort::Off,
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
    ReasoningEffort::Extra,
];

pub(crate) fn preset() -> ProviderPreset {
    let models = vec![
        "claude-sonnet-4-5".to_owned(),
        "claude-opus-4-1".to_owned(),
        "claude-3-5-haiku-latest".to_owned(),
    ];
    let mut model_reasoning_levels = BTreeMap::new();
    let mut model_vision = BTreeMap::new();
    for id in &models {
        model_reasoning_levels.insert(id.clone(), reasoning_levels_for(id));
        model_vision.insert(id.clone(), supports_vision_for(id));
    }
    ProviderPreset {
        id: "anthropic".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "Anthropic".to_owned(),
        icon: Some(ICON_SVG.to_owned()),
        protocol: "anthropic".to_owned(),
        default_base_url: "https://api.anthropic.com/v1".to_owned(),
        requires_key: true,
        env_var: None,
        models,
        model_labels: BTreeMap::new(),
        key_source: KeySource::Missing,
        base_url_override: None,
        masked_key: None,
        model_reasoning_levels,
        model_vision,
        supported_permission_modes: Vec::new(),
    }
}

pub(crate) fn reasoning_levels_for(model: &str) -> Vec<ReasoningEffort> {
    let lower = model.to_ascii_lowercase();
    if lower.contains("3-7")
        || lower.contains("3.7")
        || lower.contains("-4")
        || lower.contains("4-")
        || lower.contains("4.")
    {
        ALL_EFFORTS.to_vec()
    } else {
        Vec::new()
    }
}

pub(crate) fn supports_vision_for(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    !lower.starts_with("claude-2") && !lower.starts_with("claude-instant")
}
