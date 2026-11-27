use nacho_contracts::providers::{KeySource, ProviderPreset};

use crate::manifest::{ID, SERVICE};

pub(crate) fn preset() -> ProviderPreset {
    ProviderPreset {
        id: "anthropic".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "Anthropic".to_owned(),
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
    }
}
