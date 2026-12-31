use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, OnceLock, RwLock};

use gpui::{AssetSource, Image, ImageFormat, Result, SharedString};

type ColorSvgBucket = Vec<(Box<str>, Box<str>, Arc<Image>)>;

static PLUGIN_SVGS: OnceLock<RwLock<HashMap<String, Vec<u8>>>> = OnceLock::new();
static COLOR_SVGS: OnceLock<RwLock<HashMap<u64, ColorSvgBucket>>> = OnceLock::new();

fn svg_registry() -> &'static RwLock<HashMap<String, Vec<u8>>> {
    PLUGIN_SVGS.get_or_init(|| RwLock::new(HashMap::new()))
}

fn color_svg_registry() -> &'static RwLock<HashMap<u64, ColorSvgBucket>> {
    COLOR_SVGS.get_or_init(|| RwLock::new(HashMap::new()))
}

pub(crate) fn self_contained_svg(svg: &str) -> bool {
    let Ok(document) = roxmltree::Document::parse(svg) else {
        return false;
    };
    document.root_element().tag_name().name() == "svg"
        && document.descendants().all(|node| {
            !matches!(node.tag_name().name(), "image" | "feImage")
                && node
                    .attributes()
                    .all(|attr| attr.name() != "href" || attr.value().starts_with('#'))
        })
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

fn find_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> Option<usize> {
    if needle_lower.is_empty() || haystack.len() < needle_lower.len() {
        return None;
    }
    let first = needle_lower[0];
    let limit = haystack.len() - needle_lower.len();
    for idx in 0..=limit {
        if haystack[idx].to_ascii_lowercase() == first
            && haystack[idx..idx + needle_lower.len()].eq_ignore_ascii_case(needle_lower)
        {
            return Some(idx);
        }
    }
    None
}

fn has_explicit_color(svg: &str) -> bool {
    let bytes = svg.as_bytes();
    find_ascii_ci(bytes, b"fill=\"#").is_some()
        || find_ascii_ci(bytes, b"fill='#").is_some()
        || find_ascii_ci(bytes, b"stroke=\"#").is_some()
        || find_ascii_ci(bytes, b"stroke='#").is_some()
        || find_ascii_ci(bytes, b"stop-color=\"#").is_some()
        || find_ascii_ci(bytes, b"stop-color='#").is_some()
}

fn replace_current_color<'a>(svg: &'a str, hex: &str) -> Cow<'a, str> {
    const NEEDLE: &[u8] = b"currentcolor";
    let bytes = svg.as_bytes();
    let Some(first) = find_ascii_ci(bytes, NEEDLE) else {
        return Cow::Borrowed(svg);
    };
    let mut out = String::with_capacity(svg.len());
    out.push_str(&svg[..first]);
    out.push_str(hex);
    let mut rest_idx = first + NEEDLE.len();
    while let Some(rel) = find_ascii_ci(&bytes[rest_idx..], NEEDLE) {
        let start = rest_idx + rel;
        out.push_str(&svg[rest_idx..start]);
        out.push_str(hex);
        rest_idx = start + NEEDLE.len();
    }
    out.push_str(&svg[rest_idx..]);
    Cow::Owned(out)
}

fn color_svg_hash(svg: &str, hex: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    svg.hash(&mut hasher);
    hex.hash(&mut hasher);
    hasher.finish()
}

pub fn resolve_color_svg(icon: &str, current_color_hex: &str) -> Option<Arc<Image>> {
    let svg = inline_svg(icon)?;
    let key_hash = color_svg_hash(svg, current_color_hex);
    if let Ok(map) = color_svg_registry().read()
        && let Some(bucket) = map.get(&key_hash)
        && let Some((_, _, image)) = bucket
            .iter()
            .find(|(s, h, _)| s.as_ref() == svg && h.as_ref() == current_color_hex)
    {
        return Some(Arc::clone(image));
    }
    if !has_explicit_color(svg) {
        return None;
    }
    let resolved = replace_current_color(svg, current_color_hex);
    if !self_contained_svg(&resolved) {
        return None;
    }
    let image = Arc::new(Image::from_bytes(
        ImageFormat::Svg,
        resolved.as_bytes().to_vec(),
    ));
    if let Ok(mut map) = color_svg_registry().write() {
        let bucket = map.entry(key_hash).or_default();
        if let Some((_, _, existing)) = bucket
            .iter()
            .find(|(s, h, _)| s.as_ref() == svg && h.as_ref() == current_color_hex)
        {
            return Some(Arc::clone(existing));
        }
        bucket.push((svg.into(), current_color_hex.into(), Arc::clone(&image)));
    }
    Some(image)
}

fn icon_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub fn resolve_icon_path(icon: &str) -> String {
    if let Some(svg) = inline_svg(icon) {
        return register_svg(svg);
    }
    if icon_name(icon.trim()) {
        format!("icons/{}.svg", icon.trim())
    } else {
        "icons/image-off.svg".into()
    }
}

fn register_svg(svg: &str) -> String {
    let mut hasher = DefaultHasher::new();
    svg.hash(&mut hasher);
    let path = format!("plugin-svg/{:016x}.svg", hasher.finish());
    if svg_registry()
        .read()
        .is_ok_and(|map| map.contains_key(&path))
    {
        return path;
    }
    if !self_contained_svg(svg) {
        return "icons/image-off.svg".into();
    }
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
        if !path
            .strip_prefix("icons/")
            .and_then(|name| name.strip_suffix(".svg"))
            .is_some_and(icon_name)
        {
            return Ok(None);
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

