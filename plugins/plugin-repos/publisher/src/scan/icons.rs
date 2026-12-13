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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_published_plugin_has_artwork_even_without_a_rebuilt_binary() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let cfg = super::super::ScanConfig {
            plugins_dir: root.to_string_lossy().into_owned(),
            artifacts_dir: String::new(),
            release_base_url: String::new(),
            source_base_url: String::new(),
            min_contracts_version: String::new(),
            auth_asset_urls: Default::default(),
            auth_accept: None,
        };
        let scan = super::super::scan_plugins_with_artifacts(&cfg).unwrap();
        assert!(scan.scanned.is_empty());
        for id in scan.active_ids.keys() {
            assert!(scan.unbuilt_icons.contains_key(id), "missing icon for {id}");
        }
        let boat = include_str!("../../../../boat-client/icon.svg").trim();
        assert_eq!(scan.unbuilt_icons["nacho.acp-host-boat"], boat);
        assert_eq!(scan.unbuilt_icons["nacho.sandbox-boat"], boat);
        assert_eq!(
            scan.unbuilt_icons["nacho.runtime.cloudflare"],
            scan.unbuilt_icons["nacho.sandbox-cloudflare"]
        );
        assert_eq!(
            scan.unbuilt_icons["nacho.acp-remote"],
            include_str!("../../../../acp-remote/icon.svg").trim()
        );
        assert_ne!(
            scan.unbuilt_icons["nacho.acp-remote"],
            scan.unbuilt_icons["nacho.acp-harness-vibe"]
        );
    }
}
