use nacho_contracts::providers::{KeySource, ProviderPreset};

use crate::manifest::{ID, SERVICE};

pub(crate) fn preset() -> ProviderPreset {
    ProviderPreset {
        id: "ollama".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "Ollama (Local)".to_owned(),
        protocol: "openai-compatible".to_owned(),
        default_base_url: "http://127.0.0.1:11434/v1".to_owned(),
        requires_key: false,
        env_var: None,
        models: vec![
            "qwen2.5-coder:14b".to_owned(),
            "llama3.3".to_owned(),
            "deepseek-r1:14b".to_owned()
        ],
        key_source: KeySource::NotRequired,
        base_url_override: None,
        masked_key: None,
    }
}
