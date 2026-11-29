use nacho_contracts::providers::ProviderPreset;

use crate::models_dev::{self, ModelsDevCatalog};
use crate::store::ProviderConfig;

pub(crate) fn supports_vision(
    preset: &ProviderPreset,
    config: Option<&ProviderConfig>,
    catalog: &ModelsDevCatalog,
    model: &str,
) -> bool {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Some(&supported) = config.and_then(|cfg| cfg.fetched_vision.get(trimmed)) {
        return supported;
    }
    if let Some(&supported) = preset.model_vision.get(trimmed) {
        return supported;
    }
    if let Some(supported) = models_dev::lookup(catalog, &preset.id, trimmed) {
        return supported;
    }
    infer_vision(trimmed, &preset.protocol)
}

pub(crate) fn infer_vision(model: &str, protocol: &str) -> bool {
    let base = model.rsplit('/').next().unwrap_or(model).to_ascii_lowercase();
    if protocol == "gemini" || base.starts_with("gemini-") {
        return true;
    }
    if protocol == "anthropic" || base.starts_with("claude-") {
        return is_claude_vision(&base);
    }
    if let Some(known) = infer_openai_xai(&base) {
        return known;
    }
    infer_open_weights(&base)
}

fn is_claude_vision(base: &str) -> bool {
    !base.starts_with("claude-2") && !base.starts_with("claude-instant")
}

fn infer_openai_xai(base: &str) -> Option<bool> {
    if base.starts_with("gpt-5")
        || base.starts_with("gpt-6")
        || base.starts_with("gpt-4o")
        || base.starts_with("gpt-4.1")
        || base.starts_with("gpt-4.5")
        || base.starts_with("gpt-4-turbo")
        || base.starts_with("gpt-4-vision")
        || base.starts_with("chatgpt-4o")
    {
        return Some(true);
    }
    if base.starts_with("o1-mini")
        || base.starts_with("o1-preview")
        || base.starts_with("o3-mini")
        || base.starts_with("gpt-3")
        || base == "gpt-4"
    {
        return Some(false);
    }
    if base.starts_with("o1") || base.starts_with("o3") || base.starts_with("o4") {
        return Some(true);
    }
    if base.starts_with("grok-4")
        || base.starts_with("grok-3")
        || base.starts_with("grok-2-vision")
    {
        return Some(true);
    }
    None
}

fn infer_open_weights(base: &str) -> bool {
    if base.contains("-vl")
        || base.contains("vl-")
        || base.contains("vision")
        || base.contains("omni")
        || base.starts_with("llava")
        || base.starts_with("bakllava")
        || base.starts_with("moondream")
        || base.starts_with("pixtral")
        || base.starts_with("qvq")
    {
        return true;
    }
    if base.starts_with("deepseek-v4.1")
        || base.starts_with("kimi-k2.5")
        || base.starts_with("kimi-k2.6")
        || base.starts_with("kimi-k2.7")
        || base.starts_with("kimi-k3")
        || base.starts_with("qwen3.5")
        || base.starts_with("qwen3.6")
        || base.starts_with("qwen3.7-plus")
        || base.starts_with("qwen3.8")
        || base.starts_with("qwen4")
        || base.starts_with("glm-4v")
        || base.starts_with("glm-4.5v")
        || base.starts_with("glm-4.6v")
        || base.starts_with("glm-5v")
        || base.starts_with("glm-5.3-flash")
        || base.starts_with("minimax-m3")
        || base.starts_with("longcat-2.5")
        || base.starts_with("mimo-v2.6")
        || base.starts_with("llama-4")
        || base.starts_with("gemma-3")
        || base.starts_with("gemma3")
    {
        return true;
    }
    false
}
