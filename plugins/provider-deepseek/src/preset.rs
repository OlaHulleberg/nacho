use std::collections::BTreeMap;

use nacho_contracts::llm::ReasoningEffort;
use nacho_contracts::providers::{KeySource, ProviderPreset};

use crate::manifest::{ID, SERVICE};

const ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M3 13c2.5-5 7.5-7 13-5.5 2.4.7 4 2.5 5 4.5-1.5 3.5-5.5 6-10.5 6-3.2 0-5.8-1.5-7.5-5Z"/><circle cx="15.5" cy="11.5" r="1.2" fill="currentColor" stroke="none"/><path d="M3 13c-.8-1.8-.3-3.5 1.5-4.5"/></svg>"#;

pub(crate) fn preset() -> ProviderPreset {
    let mut model_reasoning_levels = BTreeMap::new();
    model_reasoning_levels.insert("deepseek-chat".to_owned(), Vec::new());
    model_reasoning_levels.insert(
        "deepseek-reasoner".to_owned(),
        vec![
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
        ],
    );
    let mut model_vision = BTreeMap::new();
    model_vision.insert("deepseek-chat".to_owned(), false);
    model_vision.insert("deepseek-reasoner".to_owned(), false);
    ProviderPreset {
        id: "deepseek".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "DeepSeek".to_owned(),
        icon: Some(ICON_SVG.to_owned()),
        protocol: "openai-compatible".to_owned(),
        default_base_url: "https://api.deepseek.com/v1".to_owned(),
        requires_key: true,
        env_var: None,
        models: vec![
            "deepseek-chat".to_owned(),
            "deepseek-reasoner".to_owned(),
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
