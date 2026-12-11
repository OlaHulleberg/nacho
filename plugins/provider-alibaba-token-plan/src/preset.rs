use nacho_contracts::providers::{KeySource, ProviderPreset};

use crate::manifest::{ID, SERVICE};

const ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M7.5 6.5h-2A3.5 3.5 0 0 0 2 10v4a3.5 3.5 0 0 0 3.5 3.5h2"/><path d="M16.5 6.5h2A3.5 3.5 0 0 1 22 10v4a3.5 3.5 0 0 1-3.5 3.5h-2"/><path d="M8 12h8"/></svg>"#;

pub(crate) fn preset() -> ProviderPreset {
    ProviderPreset {
        id: "alibaba-token-plan".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "Alibaba Token Plan".to_owned(),
        icon: Some(ICON_SVG.to_owned()),
        protocol: "openai-compatible".to_owned(),
        default_base_url: "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1"
            .to_owned(),
        requires_key: true,
        env_var: None,
        models: vec![
            "qwen4-max".to_owned(),
            "qwen3.8-max".to_owned(),
            "qwen3.8-flash".to_owned(),
            "qwen3.7-max".to_owned(),
            "qwen3.7-plus".to_owned(),
            "qwen3.6-plus".to_owned(),
            "qwen3.6-flash".to_owned(),
            "deepseek-v4-pro".to_owned(),
            "deepseek-v4.1-flash".to_owned(),
            "glm-5.3".to_owned(),
            "glm-5.2".to_owned(),
            "glm-5.1".to_owned(),
            "glm-5".to_owned(),
            "kimi-k2.7-code".to_owned(),
            "kimi-k2.6".to_owned(),
            "kimi-k2.5".to_owned(),
            "MiniMax-M2.5".to_owned(),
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
