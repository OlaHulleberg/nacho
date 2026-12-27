use std::sync::LazyLock;

const HTML: &str = "text/html; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const PNG: &str = "image/png";
const WEBP: &str = "image/webp";
const TTF: &str = "font/ttf";

pub struct WebAsset {
    pub path: &'static str,
    pub content_type: &'static str,
    pub bytes: &'static [u8],
    pub etag: String,
}

macro_rules! embed {
    ($path:literal, $content_type:expr) => {
        (
            $path,
            $content_type,
            include_bytes!(concat!("../web/", $path)).as_slice(),
        )
    };
}

const FILES: &[(&str, &str, &[u8])] = &[
    embed!("index.html", HTML),
    embed!("styles.css", CSS),
    embed!("app.js", JS),
    embed!("downloads.js", JS),
    embed!("patch.js", JS),
    embed!("transport.js", JS),
    embed!("state.js", JS),
    embed!("theme.js", JS),
    embed!("icons.js", JS),
    embed!("markdown.js", JS),
    embed!("keybindings.js", JS),
    embed!("mobile.js", JS),
    embed!("drawer-gesture.js", JS),
    embed!("lightbox.js", JS),
    embed!("render/lightbox.js", JS),
    embed!("render/h.js", JS),
    embed!("render/motion.js", JS),
    embed!("render/preview.js", JS),
    embed!("render/handoff.js", JS),
    embed!("render/index.js", JS),
    embed!("render/layout.js", JS),
    embed!("render/resize.js", JS),
    embed!("render/content.js", JS),
    embed!("render/controls.js", JS),
    embed!("render/hold-menu.js", JS),
    embed!("render/forms.js", JS),
    embed!("render/dropdown.js", JS),
    embed!("render/picker-sheet.js", JS),
    embed!("render/composer.js", JS),
    embed!("render/voice.js", JS),
    embed!("render/suggest.js", JS),
    embed!("render/overlays.js", JS),
    embed!("render/canvas.js", JS),
    (
        "assets/NachoColorEmoji.ttf",
        TTF,
        include_bytes!("../../../assets/fonts/NachoColorEmoji.ttf").as_slice(),
    ),
    (
        "assets/nacho-logo.png",
        PNG,
        include_bytes!("../../../assets/nacho-logo.png").as_slice(),
    ),
    (
        "assets/nacho-spinner.webp",
        WEBP,
        include_bytes!("../../../assets/nacho-spinner.webp").as_slice(),
    ),
];

static ASSETS: LazyLock<Vec<WebAsset>> = LazyLock::new(|| {
    FILES
        .iter()
        .map(|&(path, content_type, bytes)| WebAsset {
            path,
            content_type,
            bytes,
            etag: format!("\"{:016x}\"", fnv1a(bytes)),
        })
        .collect()
});

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

pub fn asset(path: &str) -> Option<&'static WebAsset> {
    let path = path.trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    ASSETS.iter().find(|asset| asset.path == path)
}

pub fn assets() -> &'static [WebAsset] {
    &ASSETS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_and_traversal_paths_are_missing() {
        assert!(asset("../Cargo.toml").is_none());
        assert!(asset("tests/fake-dom.js").is_none());
        assert!(asset("tsconfig.json").is_none());
        assert!(asset("nope.js").is_none());
    }

    #[test]
    fn every_module_import_is_embedded() {
        for entry in assets() {
            if !entry.path.ends_with(".js") && !entry.path.ends_with(".html") {
                continue;
            }
            let source = std::str::from_utf8(entry.bytes).unwrap();
            let dir = entry.path.rsplit_once('/').map_or("", |(dir, _)| dir);
            for spec in source.split("from \"").skip(1) {
                let spec = spec.split('"').next().unwrap();
                let resolved = resolve(dir, spec);
                assert!(
                    asset(&resolved).is_some(),
                    "{} imports missing {resolved}",
                    entry.path
                );
            }
        }
    }

    fn resolve(dir: &str, spec: &str) -> String {
        let mut parts: Vec<&str> = dir.split('/').filter(|part| !part.is_empty()).collect();
        for segment in spec.split('/') {
            match segment {
                "." => {}
                ".." => {
                    parts.pop();
                }
                other => parts.push(other),
            }
        }
        let joined = parts.join("/");
        joined.strip_prefix("web/").unwrap_or(&joined).to_owned()
    }
}
