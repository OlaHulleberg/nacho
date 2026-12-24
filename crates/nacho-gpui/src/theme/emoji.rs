use gpui::FontFallbacks;
use std::sync::LazyLock;

#[cfg(target_os = "macos")]
const FAMILY: &str = "Apple Color Emoji";
#[cfg(target_os = "windows")]
const FAMILY: &str = "Segoe UI Emoji";
#[cfg(target_os = "linux")]
const FAMILY: &str = "Nacho Color Emoji";
#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
const FAMILY: &str = "Noto Color Emoji";

pub fn fallbacks() -> FontFallbacks {
    static FONTS: LazyLock<FontFallbacks> =
        LazyLock::new(|| FontFallbacks::from_fonts(vec![FAMILY.to_owned()]));
    FONTS.clone()
}

#[cfg(all(feature = "desktop", target_os = "linux"))]
pub fn install(text: &gpui::TextSystem) {
    let bytes = include_bytes!("../../../../assets/fonts/NachoColorEmoji.ttf");
    if let Err(err) = text.add_fonts(vec![std::borrow::Cow::Borrowed(bytes)]) {
        eprintln!("failed to load emoji font: {err}");
    }
}
