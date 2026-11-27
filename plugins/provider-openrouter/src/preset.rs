use nacho_contracts::providers::{KeySource, ProviderPreset};

use crate::manifest::{ID, SERVICE};

pub(crate) fn preset() -> ProviderPreset {
    ProviderPreset {
        id: "openrouter".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "OpenRouter".to_owned(),
        protocol: "openai-compatible".to_owned(),
        default_base_url: "https://openrouter.ai/api/v1".to_owned(),
        requires_key: true,
        env_var: None,
        models: vec![
            "google/gemini-2.5-pro".to_owned(),
            "openai/gpt-4.1".to_owned(),
            "deepseek/deepseek-chat-v3-0324".to_owned(),
            "anthropic/claude-haiku-4.5".to_owned()
        ],
        key_source: KeySource::Missing,
        base_url_override: None,
        masked_key: None,
    }
}
