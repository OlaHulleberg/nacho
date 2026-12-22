use std::fs;
use std::path::Path;

use super::toml_string;

pub(super) fn load(dir: &Path, manifest: &str) -> Result<Option<String>, String> {
    let shared = manifest
        .split_once("[package.metadata.nacho]")
        .and_then(|(_, section)| section.split('[').next())
        .and_then(|section| toml_string(section, "icon"));
    let asset = dir.join(shared.as_deref().unwrap_or("icon.svg"));
    if shared.is_none() && !asset.exists() {
        return Ok(inline_icon(dir));
    }
    let root = dir
        .parent()
        .unwrap_or(dir)
        .canonicalize()
        .map_err(|err| err.to_string())?;
    let path = asset
        .canonicalize()
        .map_err(|err| format!("{}: {err}", asset.display()))?;
    if !path.starts_with(root) || path.extension().is_none_or(|ext| ext != "svg") {
        return Err(format!(
            "expected an SVG under the plugins directory: {}",
            asset.display()
        ));
    }
    let src = fs::read_to_string(&path).map_err(|err| format!("{}: {err}", path.display()))?;
    svg(src.trim())
        .map(|icon| Some(icon.to_owned()))
        .ok_or_else(|| format!("invalid plugin icon: {}", path.display()))
}

fn inline_icon(dir: &Path) -> Option<String> {
    for rel in [
        "src/manifest.rs",
        "src/preset.rs",
        "src/lib.rs",
        "src/api.rs",
    ] {
        let Ok(src) = fs::read_to_string(dir.join(rel)) else {
            continue;
        };
        if let Some((_, declaration)) = src.split_once("const ICON_SVG:")
            && let Some(declaration) = declaration.lines().next()
            && let Some(start) = declaration.find("<svg")
            && let Some(end) = declaration[start..].find("</svg>")
        {
            return svg(&declaration[start..start + end + "</svg>".len()]).map(str::to_owned);
        }
    }
    None
}

fn svg(src: &str) -> Option<&str> {
    let lower = src.to_ascii_lowercase();
    (src.starts_with("<svg")
        && src.ends_with("</svg>")
        && !lower.contains("<script")
        && !lower.contains("javascript:"))
    .then_some(src)
}
