use std::collections::BTreeMap;

use nacho_contracts::llm::ReasoningEffort;
use nacho_contracts::providers::{KeySource, ProviderPreset};

use crate::manifest::{ID, SERVICE};

const ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><path d="M12 2c.7 5.2 4.8 9.3 10 10-5.2.7-9.3 4.8-10 10-.7-5.2-4.8-9.3-10-10 5.2-.7 9.3-4.8 10-10Z"/></svg>"#;

const ALL_EFFORTS: [ReasoningEffort; 5] = [
    ReasoningEffort::Off,
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
    ReasoningEffort::Extra,
];

const ALWAYS_ON_EXTRA: [ReasoningEffort; 4] = [
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
    ReasoningEffort::Extra,
];

const STANDARD: [ReasoningEffort; 3] = [
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
];

pub(crate) fn preset() -> ProviderPreset {
    let models = vec![
        "gemini-2.5-pro".to_owned(),
        "gemini-2.5-flash".to_owned(),
    ];
    let mut model_reasoning_levels = BTreeMap::new();
    let mut model_vision = BTreeMap::new();
    for id in &models {
        model_reasoning_levels.insert(id.clone(), reasoning_levels_for(id));
        model_vision.insert(id.clone(), true);
    }
    ProviderPreset {
        id: "gemini".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "Google Gemini".to_owned(),
        icon: Some(ICON_SVG.to_owned()),
        protocol: "gemini".to_owned(),
        default_base_url: "https://generativelanguage.googleapis.com/v1beta".to_owned(),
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
    if lower.starts_with("gemini-2.5-pro") {
        return ALWAYS_ON_EXTRA.to_vec();
    }
    if lower.starts_with("gemini-2.5-flash")
        || lower.starts_with("gemini-3")
        || lower.starts_with("gemini-4")
    {
        return ALL_EFFORTS.to_vec();
    }
    if lower.contains("thinking") {
        return STANDARD.to_vec();
    }
    Vec::new()
}
