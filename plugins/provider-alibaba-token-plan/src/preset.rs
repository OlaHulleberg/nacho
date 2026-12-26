use nacho_contracts::providers::{FastModelCandidate, KeySource, ProviderPreset};

use crate::manifest::{ID, SERVICE};

pub(crate) const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M14.752 4.64h5.274C22.242 4.64 24 6.475 24 8.691V15.8a3.947 3.947 0 01-3.974 3.975h-5.274l1.299-1.835 3.822-1.222c.688-.23 1.146-.918 1.146-1.605v-5.81c0-.687-.458-1.375-1.146-1.605L16.05 6.475l-1.3-1.835zM2.98 15.111c0 .688.46 1.376 1.147 1.606l3.822 1.146 1.3 1.835H3.974A3.947 3.947 0 010 15.723V8.69c0-2.216 1.758-4.05 3.975-4.05h5.273L7.95 6.474 4.127 7.697c-.688.23-1.146.918-1.146 1.606v5.808z" fill="#FF6A00"/><path d="M16.051 11.213H8.025v1.835h8.026v-1.835z" fill="#FF6A00"/></svg>"##;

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
        fast_models: fast_models(),
        fast_text_ready: false,
        model_labels: std::collections::BTreeMap::new(),
        key_source: KeySource::Missing,
        base_url_override: None,
        masked_key: None,
        model_reasoning_levels: Default::default(),
        model_reasoning_options: Default::default(),
        model_service_tiers: Default::default(),
        model_audio: Default::default(),
        model_vision: Default::default(),
        supported_permission_modes: Vec::new(),
    }
}

fn fast_models() -> Vec<FastModelCandidate> {
    [
        ("deepseek-v4.1-flash-1017", 720),
        ("deepseek-v4.1-flash", 700),
        ("qwen3.8-flash", 600),
    ]
    .into_iter()
    .map(|(model, priority)| FastModelCandidate {
        model: model.to_owned(),
        priority,
    })
    .collect()
}
