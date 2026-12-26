use std::collections::BTreeMap;

use nacho_contracts::llm::ReasoningEffort;
use nacho_contracts::providers::{FastModelCandidate, KeySource, ProviderPreset};

use crate::manifest::{ID, SERVICE};

pub(crate) const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#D97757" fill-rule="evenodd" d="M13.827 3.52h3.603L24 20h-3.603l-6.57-16.48zm-7.258 0h3.767L16.906 20h-3.674l-1.343-3.461H5.017l-1.344 3.46H0L6.57 3.522zm4.132 9.959L8.453 7.687 6.205 13.48H10.7z"/></svg>"##;

const ALL_EFFORTS: [ReasoningEffort; 5] = [
    ReasoningEffort::Off,
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
    ReasoningEffort::Extra,
];

pub(crate) fn preset() -> ProviderPreset {
    let models = vec![
        "claude-sonnet-4-5".to_owned(),
        "claude-opus-4-1".to_owned(),
        "claude-3-5-haiku-latest".to_owned(),
    ];
    let mut model_reasoning_levels = BTreeMap::new();
    let mut model_vision = BTreeMap::new();
    for id in &models {
        model_reasoning_levels.insert(id.clone(), reasoning_levels_for(id));
        model_vision.insert(id.clone(), supports_vision_for(id));
    }
    ProviderPreset {
        id: "anthropic".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "Anthropic".to_owned(),
        icon: Some(ICON_SVG.to_owned()),
        protocol: "anthropic".to_owned(),
        default_base_url: "https://api.anthropic.com/v1".to_owned(),
        requires_key: true,
        env_var: None,
        models,
        fast_models: fast_models(),
        fast_text_ready: false,
        model_labels: BTreeMap::new(),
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

pub(crate) fn reasoning_levels_for(model: &str) -> Vec<ReasoningEffort> {
    let lower = model.to_ascii_lowercase();
    if lower.contains("3-7")
        || lower.contains("3.7")
        || lower.contains("-4")
        || lower.contains("4-")
        || lower.contains("4.")
    {
        ALL_EFFORTS.to_vec()
    } else {
        Vec::new()
    }
}

pub(crate) fn supports_vision_for(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    !lower.starts_with("claude-2") && !lower.starts_with("claude-instant")
}

fn fast_models() -> Vec<FastModelCandidate> {
    vec![FastModelCandidate {
        model: "claude-haiku-5-5".to_owned(),
        priority: 800,
    }]
}
