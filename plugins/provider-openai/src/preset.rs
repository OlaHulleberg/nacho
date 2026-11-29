use nacho_contracts::providers::{KeySource, ProviderPreset};

use crate::manifest::{ID, SERVICE};

const ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3a4.5 4.5 0 0 1 4.1 2.7A4.5 4.5 0 0 1 20 10a4.5 4.5 0 0 1-1.9 3.7A4.5 4.5 0 0 1 16 20a4.5 4.5 0 0 1-4.1-2.7A4.5 4.5 0 0 1 8 20a4.5 4.5 0 0 1-4-4.5 4.5 4.5 0 0 1 1.9-3.7A4.5 4.5 0 0 1 8 4a4.5 4.5 0 0 1 4-1Z"/><polygon points="12 8.5 15 10.2 15 13.8 12 15.5 9 13.8 9 10.2"/></svg>"#;

pub(crate) fn preset() -> ProviderPreset {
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
        models: vec![
            "gpt-4.1".to_owned(),
            "gpt-4.1-mini".to_owned(),
            "o3-mini".to_owned()
        ],
        key_source: KeySource::Missing,
        base_url_override: None,
        masked_key: None,
        model_reasoning_levels: Default::default(),
        model_vision: Default::default(),
    }
}
