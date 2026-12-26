use std::collections::BTreeMap;

use nacho_contracts::llm::ReasoningEffort;
use nacho_contracts::providers::{FastModelCandidate, KeySource, ProviderPreset};

use crate::manifest::{ID, SERVICE};

pub(crate) const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#10A37F" fill-rule="evenodd" d="M9.205 8.658v-2.26c0-.19.072-.333.238-.428l4.543-2.616c.619-.357 1.356-.523 2.117-.523 2.854 0 4.662 2.212 4.662 4.566 0 .167 0 .357-.024.547l-4.71-2.759a.797.797 0 00-.856 0l-5.97 3.473zm10.609 8.8V12.06c0-.333-.143-.57-.429-.737l-5.97-3.473 1.95-1.118a.433.433 0 01.476 0l4.543 2.617c1.309.76 2.189 2.378 2.189 3.948 0 1.808-1.07 3.473-2.76 4.163zM7.802 12.703l-1.95-1.142c-.167-.095-.239-.238-.239-.428V5.899c0-2.545 1.95-4.472 4.591-4.472 1 0 1.927.333 2.712.928L8.23 5.067c-.285.166-.428.404-.428.737v6.898zM12 15.128l-2.795-1.57v-3.33L12 8.658l2.795 1.57v3.33L12 15.128zm1.796 7.23c-1 0-1.927-.332-2.712-.927l4.686-2.712c.285-.166.428-.404.428-.737v-6.898l1.974 1.142c.167.095.238.238.238.428v5.233c0 2.545-1.974 4.472-4.614 4.472zm-5.637-5.303l-4.544-2.617c-1.308-.761-2.188-2.378-2.188-3.948A4.482 4.482 0 014.21 6.327v5.423c0 .333.143.571.428.738l5.947 3.449-1.95 1.118a.432.432 0 01-.476 0zm-.262 3.9c-2.688 0-4.662-2.021-4.662-4.519 0-.19.024-.38.047-.57l4.686 2.71c.286.167.571.167.856 0l5.97-3.448v2.26c0 .19-.07.333-.237.428l-4.543 2.616c-.619.357-1.356.523-2.117.523zm5.899 2.83a5.947 5.947 0 005.827-4.756C22.287 18.339 24 15.84 24 13.296c0-1.665-.713-3.282-1.998-4.448.119-.5.19-.999.19-1.498 0-3.401-2.759-5.947-5.946-5.947-.642 0-1.26.095-1.88.31A5.962 5.962 0 0010.205 0a5.947 5.947 0 00-5.827 4.757C1.713 5.447 0 7.945 0 10.49c0 1.666.713 3.283 1.998 4.448-.119.5-.19 1-.19 1.499 0 3.401 2.759 5.946 5.946 5.946.642 0 1.26-.095 1.88-.309a5.96 5.96 0 004.162 1.713z"/></svg>"##;

const ALL_EFFORTS: [ReasoningEffort; 5] = [
    ReasoningEffort::Off,
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
    ReasoningEffort::Extra,
];

const STANDARD: [ReasoningEffort; 3] = [
    ReasoningEffort::Low,
    ReasoningEffort::Medium,
    ReasoningEffort::High,
];

pub(crate) fn preset() -> ProviderPreset {
    let models = vec![
        "gpt-4.1".to_owned(),
        "gpt-4.1-mini".to_owned(),
        "o3-mini".to_owned(),
        "gpt-audio".to_owned(),
    ];
    let mut model_reasoning_levels = BTreeMap::new();
    let mut model_vision = BTreeMap::new();
    for id in &models {
        model_reasoning_levels.insert(id.clone(), reasoning_levels_for(id));
        model_vision.insert(id.clone(), supports_vision_for(id));
    }
    ProviderPreset {
        id: "openai".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        label: "OpenAI".to_owned(),
        icon: Some(ICON_SVG.to_owned()),
        protocol: "openai-compatible".to_owned(),
        default_base_url: "https://api.openai.com/v1".to_owned(),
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
        model_audio: BTreeMap::from([("gpt-audio".to_owned(), true)]),
        model_vision,
        supported_permission_modes: Vec::new(),
    }
}

pub(crate) fn is_chat_model(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    let allowed = lower.starts_with("gpt-")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
        || lower.starts_with("chatgpt-");
    let excluded = lower.contains("realtime")
        || lower.contains("transcribe")
        || lower.contains("tts")
        || lower.contains("image")
        || lower.contains("search");
    allowed && !excluded
}

pub(crate) fn reasoning_levels_for(model: &str) -> Vec<ReasoningEffort> {
    let lower = model.to_ascii_lowercase();
    if lower.starts_with("gpt-5") {
        ALL_EFFORTS.to_vec()
    } else if lower.starts_with("o1") || lower.starts_with("o3") || lower.starts_with("o4") {
        STANDARD.to_vec()
    } else {
        Vec::new()
    }
}

pub(crate) fn supports_vision_for(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    if lower.starts_with("o1-mini")
        || lower.starts_with("o1-preview")
        || lower.starts_with("o3-mini")
        || lower.starts_with("gpt-3")
        || lower == "gpt-4"
    {
        return false;
    }
    lower.starts_with("gpt-5")
        || lower.starts_with("gpt-6")
        || lower.starts_with("gpt-4o")
        || lower.starts_with("gpt-4.1")
        || lower.starts_with("gpt-4.5")
        || lower.starts_with("gpt-4-turbo")
        || lower.starts_with("gpt-4-vision")
        || lower.starts_with("chatgpt-4o")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
}

fn fast_models() -> Vec<FastModelCandidate> {
    vec![FastModelCandidate {
        model: "gpt-6-luna".to_owned(),
        priority: 900,
    }]
}
