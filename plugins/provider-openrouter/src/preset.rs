use std::collections::BTreeMap;

use nacho_contracts::llm::ReasoningEffort;
use nacho_contracts::providers::{FastModelCandidate, KeySource, ProviderPreset};

use crate::manifest::{ID, SERVICE};

pub(crate) const ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="currentColor" fill-rule="evenodd" d="M18.654 3.87a5.087 5.087 0 110 10.174L23.7 19.09c.64.641.187 1.737-.72 1.737H8.48a8.479 8.479 0 010-16.958h10.175zM8.479 7.26a5.087 5.087 0 100 10.176 5.087 5.087 0 000-10.175z"/></svg>"#;

pub(crate) fn preset() -> ProviderPreset {
    let mut model_reasoning_levels = BTreeMap::new();
    model_reasoning_levels.insert(
        "google/gemini-2.5-pro".to_owned(),
        vec![
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::Extra,
        ],
    );
    model_reasoning_levels.insert(
        "anthropic/claude-haiku-4.5".to_owned(),
        vec![
            ReasoningEffort::Off,
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::Extra,
        ],
    );
    let mut model_vision = BTreeMap::new();
    model_vision.insert("google/gemini-2.5-pro".to_owned(), true);
    model_vision.insert("openai/gpt-4.1".to_owned(), true);
    model_vision.insert("deepseek/deepseek-chat-v3-0324".to_owned(), false);
    model_vision.insert("anthropic/claude-haiku-4.5".to_owned(), true);
    ProviderPreset {
        id: "openrouter".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "OpenRouter".to_owned(),
        icon: Some(ICON_SVG.to_owned()),
        protocol: "openai-compatible".to_owned(),
        default_base_url: "https://openrouter.ai/api/v1".to_owned(),
        requires_key: true,
        env_var: None,
        models: vec![
            "google/gemini-2.5-pro".to_owned(),
            "openai/gpt-4.1".to_owned(),
            "deepseek/deepseek-chat-v3-0324".to_owned(),
            "anthropic/claude-haiku-4.5".to_owned(),
        ],
        fast_models: fast_models(),
        fast_text_ready: false,
        model_labels: std::collections::BTreeMap::new(),
        key_source: KeySource::Missing,
        base_url_override: None,
        masked_key: None,
        model_reasoning_levels,
        model_reasoning_options: BTreeMap::new(),
        model_service_tiers: Default::default(),
        model_audio: Default::default(),
        model_vision,
        supported_permission_modes: Vec::new(),
    }
}

fn fast_models() -> Vec<FastModelCandidate> {
    [
        ("openai/gpt-6-luna", 850),
        ("anthropic/claude-haiku-5.5", 760),
        ("deepseek/deepseek-v4.1-flash-1017", 710),
        ("deepseek/deepseek-v4.1-flash", 690),
        ("google/gemini-2.5-flash-lite", 640),
        ("qwen/qwen3.8-flash", 590),
        ("z-ai/glm-5.3-flash", 540),
        ("mistralai/mistral-small", 490),
    ]
    .into_iter()
    .map(|(model, priority)| FastModelCandidate {
        model: model.to_owned(),
        priority,
    })
    .collect()
}
