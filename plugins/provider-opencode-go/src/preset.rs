use nacho_contracts::providers::{KeySource, ProviderPreset};

use crate::manifest::{ID, SERVICE};

pub(crate) const ROOT_URL: &str = "https://opencode.ai/inference/go";
pub(crate) const OPENAI_BASE_URL: &str = "https://opencode.ai/inference/go/openai/v1";

const ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><rect x="4" y="3" width="16" height="18" rx="3"/><rect x="8.5" y="7.5" width="7" height="9" rx="1"/></svg>"#;

pub(crate) fn preset() -> ProviderPreset {
    ProviderPreset {
        id: "opencode-go".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "OpenCode Go".to_owned(),
        icon: Some(ICON_SVG.to_owned()),
        protocol: SERVICE.to_owned(),
        default_base_url: OPENAI_BASE_URL.to_owned(),
        requires_key: true,
        env_var: None,
        models: vec![
            "qwen4-max".to_owned(),
            "qwen3.8-max".to_owned(),
            "qwen3.8-flash".to_owned(),
            "qwen3.7-plus".to_owned(),
            "glm-5.3".to_owned(),
            "glm-5.3-flash".to_owned(),
            "glm-5.2".to_owned(),
            "kimi-k3.1-pro".to_owned(),
            "kimi-k3".to_owned(),
            "kimi-k2.7-code".to_owned(),
            "deepseek-v4-pro".to_owned(),
            "deepseek-v4.1-flash".to_owned(),
            "minimax-m3".to_owned(),
            "minimax-m3.1-flash".to_owned(),
            "minimax-m2.7".to_owned(),
            "gpt-6-luna".to_owned(),
            "gpt-5.6-luna".to_owned(),
            "claude-haiku-5-5".to_owned(),
            "gemini-4-argon".to_owned(),
            "grok-4.7".to_owned(),
            "mimo-v2.6-pro".to_owned(),
            "mimo-v2.6-flash".to_owned(),
            "mimo-v2.5-pro".to_owned(),
            "step-5-preview".to_owned(),
            "longcat-2.5".to_owned(),
        ],
        model_labels: std::collections::BTreeMap::new(),
        key_source: KeySource::Missing,
        base_url_override: None,
        masked_key: None,
        model_reasoning_levels: Default::default(),
        model_vision: Default::default(),
        supported_permission_modes: Vec::new(),
    }
}
