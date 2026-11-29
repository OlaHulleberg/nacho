use nacho_contracts::providers::{KeySource, ProviderPreset};

use crate::manifest::{ID, SERVICE};

const ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><path d="M12 2c.7 5.2 4.8 9.3 10 10-5.2.7-9.3 4.8-10 10-.7-5.2-4.8-9.3-10-10 5.2-.7 9.3-4.8 10-10Z"/></svg>"#;

pub(crate) fn preset() -> ProviderPreset {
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
        models: vec![
            "gemini-2.5-pro".to_owned(),
            "gemini-2.5-flash".to_owned()
        ],
        key_source: KeySource::Missing,
        base_url_override: None,
        masked_key: None,
        model_reasoning_levels: Default::default(),
        model_vision: Default::default(),
    }
}
