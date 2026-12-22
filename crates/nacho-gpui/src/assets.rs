use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, OnceLock, RwLock};

use gpui::{AssetSource, Image, ImageFormat, Result, SharedString};

static PLUGIN_SVGS: OnceLock<RwLock<HashMap<String, Vec<u8>>>> = OnceLock::new();
static COLOR_SVGS: OnceLock<RwLock<HashMap<String, Arc<Image>>>> = OnceLock::new();

fn svg_registry() -> &'static RwLock<HashMap<String, Vec<u8>>> {
    PLUGIN_SVGS.get_or_init(|| RwLock::new(HashMap::new()))
}

fn color_svg_registry() -> &'static RwLock<HashMap<String, Arc<Image>>> {
    COLOR_SVGS.get_or_init(|| RwLock::new(HashMap::new()))
}

fn inline_svg(icon: &str) -> Option<&str> {
    let trimmed = icon.trim();
    trimmed
        .strip_prefix("svg:")
        .map(str::trim)
        .filter(|body| body.starts_with("<svg"))
        .or_else(|| trimmed.starts_with("<svg").then_some(trimmed))
}

pub fn icon_label(icon: &str) -> Option<String> {
    let svg = inline_svg(icon).filter(|svg| svg.contains("aria-label"))?;
    let document = roxmltree::Document::parse(svg).ok()?;
    let label = document.root_element().attribute("aria-label")?.trim();
    (!label.is_empty()).then(|| label.to_owned())
}

fn has_explicit_color(svg: &str) -> bool {
    let lower = svg.to_ascii_lowercase();
    lower.contains("fill=\"#")
        || lower.contains("fill='#")
        || lower.contains("stroke=\"#")
        || lower.contains("stroke='#")
        || lower.contains("stop-color=\"#")
        || lower.contains("stop-color='#")
}

fn replace_current_color(svg: &str, hex: &str) -> String {
    let lower = svg.to_ascii_lowercase();
    let needle = "currentcolor";
    let mut out = String::with_capacity(svg.len());
    let mut rest_idx = 0;
    while let Some(rel) = lower[rest_idx..].find(needle) {
        let start = rest_idx + rel;
        out.push_str(&svg[rest_idx..start]);
        out.push_str(hex);
        rest_idx = start + needle.len();
    }
    out.push_str(&svg[rest_idx..]);
    out
}

pub fn resolve_color_svg(icon: &str, current_color_hex: &str) -> Option<Arc<Image>> {
    let svg = inline_svg(icon)?;
    if !has_explicit_color(svg) {
        return None;
    }
    let resolved = replace_current_color(svg, current_color_hex);
    if let Ok(map) = color_svg_registry().read()
        && let Some(image) = map.get(&resolved)
    {
        return Some(Arc::clone(image));
    }
    let image = Arc::new(Image::from_bytes(
        ImageFormat::Svg,
        resolved.as_bytes().to_vec(),
    ));
    if let Ok(mut map) = color_svg_registry().write() {
        return Some(Arc::clone(map.entry(resolved).or_insert_with(|| image)));
    }
    Some(image)
}

pub fn resolve_icon_path(icon: &str) -> String {
    if let Some(svg) = inline_svg(icon) {
        return register_svg(svg);
    }
    format!("icons/{}.svg", icon.trim())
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
        let path = match path {
            "icons/bar-chart-2.svg" => "icons/chart-column.svg",
            "icons/alert-triangle.svg" => "icons/triangle-alert.svg",
            "icons/alert-circle.svg" => "icons/circle-alert.svg",
            "icons/check-circle.svg" => "icons/circle-check.svg",
            "icons/x-circle.svg" => "icons/circle-x.svg",
            "icons/more-horizontal.svg" => "icons/ellipsis.svg",
            "icons/trash-2.svg" => "icons/trash.svg",
            "icons/edit.svg" => "icons/square-pen.svg",
            "icons/loader.svg" => "icons/loader-circle.svg",
            "icons/history.svg" => "icons/clock.svg",
            "icons/sidebar.svg" => "icons/panel-left.svg",
            "icons/bolt.svg" => "icons/zap.svg",
            "icons/home.svg" => "icons/house.svg",
            other => other,
        };
        gpui_kit_assets::AllAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit_assets::AllAssets.list(path)
    }
}
