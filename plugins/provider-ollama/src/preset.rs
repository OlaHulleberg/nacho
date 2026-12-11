use nacho_contracts::providers::{KeySource, ProviderPreset};

use crate::manifest::{ID, SERVICE};

const ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M8 4v5a4 4 0 0 0 8 0V4"/><path d="M6 15a6 6 0 0 1 12 0v5H6v-5Z"/><circle cx="10" cy="14" r="0.8" fill="currentColor" stroke="none"/><circle cx="14" cy="14" r="0.8" fill="currentColor" stroke="none"/></svg>"#;

pub(crate) fn preset() -> ProviderPreset {
    ProviderPreset {
        id: "ollama".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "Ollama (Local)".to_owned(),
        icon: Some(ICON_SVG.to_owned()),
        protocol: "openai-compatible".to_owned(),
        default_base_url: "http://127.0.0.1:11434/v1".to_owned(),
        requires_key: false,
        env_var: None,
        models: Vec::new(),
        model_labels: std::collections::BTreeMap::new(),
        key_source: KeySource::Missing,
        base_url_override: None,
        masked_key: None,
        model_reasoning_levels: Default::default(),
        model_vision: Default::default(),
        supported_permission_modes: Vec::new(),
    }
}
