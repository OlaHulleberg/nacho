use nacho_contracts::providers::{KeySource, ProviderPreset};

use crate::manifest::{ID, SERVICE};

pub(crate) fn preset() -> ProviderPreset {
    ProviderPreset {
        id: "gemini".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "Google Gemini".to_owned(),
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
    }
}
