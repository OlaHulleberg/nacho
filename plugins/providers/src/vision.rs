use nacho_contracts::providers::ProviderPreset;

use crate::store::ProviderConfig;

pub(crate) fn supports_vision(
    preset: &ProviderPreset,
    config: Option<&ProviderConfig>,
    catalog_vision: Option<bool>,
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
    if let Some(supported) = catalog_vision {
        return supported;
    }
    infer_generic_vision(trimmed)
}

fn infer_generic_vision(model: &str) -> bool {
    let base = model.rsplit('/').next().unwrap_or(model).to_ascii_lowercase();
    base.contains("-vl")
        || base.contains("vl-")
        || base.contains("vision")
        || base.contains("omni")
        || base.contains("multimodal")
}
