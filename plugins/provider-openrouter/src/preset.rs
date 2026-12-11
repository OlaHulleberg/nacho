use std::collections::BTreeMap;

use nacho_contracts::llm::ReasoningEffort;
use nacho_contracts::providers::{KeySource, ProviderPreset};

use crate::manifest::{ID, SERVICE};

const ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12h6l5-6h7"/><path d="M18 3l3 3-3 3"/><path d="M9 12l5 6h7"/><path d="M18 15l3 3-3 3"/></svg>"#;

pub(crate) fn preset() -> ProviderPreset {
    let mut model_reasoning_levels = BTreeMap::new();
    model_reasoning_levels.insert(
        "google/gemini-2.5-pro".to_owned(),
        vec![
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::Extra,
        ],
    );
    model_reasoning_levels.insert(
        "anthropic/claude-haiku-4.5".to_owned(),
        vec![
            ReasoningEffort::Off,
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::Extra,
        ],
    );
    let mut model_vision = BTreeMap::new();
    model_vision.insert("google/gemini-2.5-pro".to_owned(), true);
    model_vision.insert("openai/gpt-4.1".to_owned(), true);
    model_vision.insert("deepseek/deepseek-chat-v3-0324".to_owned(), false);
    model_vision.insert("anthropic/claude-haiku-4.5".to_owned(), true);
    ProviderPreset {
        id: "openrouter".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "OpenRouter".to_owned(),
        icon: Some(ICON_SVG.to_owned()),
        protocol: "openai-compatible".to_owned(),
        default_base_url: "https://openrouter.ai/api/v1".to_owned(),
        requires_key: true,
        env_var: None,
        models: vec![
            "google/gemini-2.5-pro".to_owned(),
            "openai/gpt-4.1".to_owned(),
            "deepseek/deepseek-chat-v3-0324".to_owned(),
            "anthropic/claude-haiku-4.5".to_owned(),
        ],
        model_labels: std::collections::BTreeMap::new(),
        key_source: KeySource::Missing,
        base_url_override: None,
        masked_key: None,
        model_reasoning_levels,
        model_vision,
        supported_permission_modes: Vec::new(),
    }
}
