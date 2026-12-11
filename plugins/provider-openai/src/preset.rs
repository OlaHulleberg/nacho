use std::collections::BTreeMap;

use nacho_contracts::llm::ReasoningEffort;
use nacho_contracts::providers::{KeySource, ProviderPreset};

use crate::manifest::{ID, SERVICE};

const ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3a4.5 4.5 0 0 1 4.1 2.7A4.5 4.5 0 0 1 20 10a4.5 4.5 0 0 1-1.9 3.7A4.5 4.5 0 0 1 16 20a4.5 4.5 0 0 1-4.1-2.7A4.5 4.5 0 0 1 8 20a4.5 4.5 0 0 1-4-4.5 4.5 4.5 0 0 1 1.9-3.7A4.5 4.5 0 0 1 8 4a4.5 4.5 0 0 1 4-1Z"/><polygon points="12 8.5 15 10.2 15 13.8 12 15.5 9 13.8 9 10.2"/></svg>"#;

const ALL_EFFORTS: [ReasoningEffort; 5] = [
    ReasoningEffort::Off,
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
        "gpt-4.1".to_owned(),
        "gpt-4.1-mini".to_owned(),
        "o3-mini".to_owned(),
    ];
    let mut model_reasoning_levels = BTreeMap::new();
    let mut model_vision = BTreeMap::new();
    for id in &models {
        model_reasoning_levels.insert(id.clone(), reasoning_levels_for(id));
        model_vision.insert(id.clone(), supports_vision_for(id));
    }
    ProviderPreset {
        id: "openai".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "OpenAI".to_owned(),
        icon: Some(ICON_SVG.to_owned()),
        protocol: "openai-compatible".to_owned(),
        default_base_url: "https://api.openai.com/v1".to_owned(),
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

pub(crate) fn is_chat_model(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    let allowed = lower.starts_with("gpt-")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
        || lower.starts_with("chatgpt-");
    let excluded = lower.contains("audio")
        || lower.contains("realtime")
        || lower.contains("transcribe")
        || lower.contains("tts")
        || lower.contains("image")
        || lower.contains("search");
    allowed && !excluded
}

pub(crate) fn reasoning_levels_for(model: &str) -> Vec<ReasoningEffort> {
    let lower = model.to_ascii_lowercase();
    if lower.starts_with("gpt-5") {
        ALL_EFFORTS.to_vec()
    } else if lower.starts_with("o1") || lower.starts_with("o3") || lower.starts_with("o4") {
        STANDARD.to_vec()
    } else {
        Vec::new()
    }
}

pub(crate) fn supports_vision_for(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    if lower.starts_with("o1-mini")
        || lower.starts_with("o1-preview")
        || lower.starts_with("o3-mini")
        || lower.starts_with("gpt-3")
        || lower == "gpt-4"
    {
        return false;
    }
    lower.starts_with("gpt-5")
        || lower.starts_with("gpt-6")
        || lower.starts_with("gpt-4o")
        || lower.starts_with("gpt-4.1")
        || lower.starts_with("gpt-4.5")
        || lower.starts_with("gpt-4-turbo")
        || lower.starts_with("gpt-4-vision")
        || lower.starts_with("chatgpt-4o")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
}
