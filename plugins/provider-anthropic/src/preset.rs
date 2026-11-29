use nacho_contracts::providers::{KeySource, ProviderPreset};

use crate::manifest::{ID, SERVICE};

const ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><path d="M14.2 4h2.5L22 20h-2.6L14.2 4ZM7.1 4h2.7L15 20h-2.6l-1.1-3.5H5.7L4.6 20H2L7.1 4Zm-.7 10.3h4.1L8.4 7.7l-2 6.6Z"/></svg>"#;

pub(crate) fn preset() -> ProviderPreset {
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
        models: vec![
            "claude-sonnet-4-5".to_owned(),
            "claude-opus-4-1".to_owned(),
            "claude-3-5-haiku-latest".to_owned()
        ],
        key_source: KeySource::Missing,
        base_url_override: None,
        masked_key: None,
        model_reasoning_levels: Default::default(),
        model_vision: Default::default(),
    }
}
