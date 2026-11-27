use nacho_contracts::providers::{KeySource, ProviderPreset};

use crate::manifest::{ID, SERVICE};

pub(crate) fn preset() -> ProviderPreset {
    ProviderPreset {
        id: "openai".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "OpenAI".to_owned(),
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
    }
}
