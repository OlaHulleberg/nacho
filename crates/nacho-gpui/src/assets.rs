use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{OnceLock, RwLock};

use gpui::{AssetSource, Result, SharedString};

static PLUGIN_SVGS: OnceLock<RwLock<HashMap<String, Vec<u8>>>> = OnceLock::new();

fn svg_registry() -> &'static RwLock<HashMap<String, Vec<u8>>> {
    PLUGIN_SVGS.get_or_init(|| RwLock::new(HashMap::new()))
}

pub fn resolve_icon_path(icon: &str) -> String {
    let trimmed = icon.trim();
    let inline = trimmed
        .strip_prefix("svg:")
        .map(str::trim)
        .filter(|body| body.starts_with("<svg"))
        .or_else(|| trimmed.starts_with("<svg").then_some(trimmed));
    if let Some(svg) = inline {
        return register_svg(svg);
    }
    format!("icons/{trimmed}.svg")
}

fn register_svg(svg: &str) -> String {
    let mut hasher = DefaultHasher::new();
    svg.hash(&mut hasher);
    let path = format!("plugin-svg/{:016x}.svg", hasher.finish());
    if let Ok(mut map) = svg_registry().write() {
        map.entry(path.clone())
            .or_insert_with(|| svg.as_bytes().to_vec());
    }
    path
}

pub struct NachoAssets;

impl AssetSource for NachoAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path.starts_with("plugin-svg/")
            && let Ok(map) = svg_registry().read()
            && let Some(bytes) = map.get(path)
        {
            return Ok(Some(Cow::Owned(bytes.clone())));
        }
        gpui_kit_assets::AllAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit_assets::AllAssets.list(path)
    }
}
