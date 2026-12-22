pub(crate) mod emoji;

use gpui::{App, Hsla, rgb, rgba};
use gpui_component::{Theme, ThemeMode};
use nacho_contracts::ui::ThemePatch;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NachoThemeMode {
    #[default]
    Dark,
    Light,
}

impl NachoThemeMode {
    pub fn palette(self) -> NachoPalette {
        NachoPalette::for_mode(self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NachoPalette {
    pub canvas: Hsla,
    pub panel: Hsla,
    pub card: Hsla,
    pub control: Hsla,
    pub hover: Hsla,
    pub pressed: Hsla,
    pub code_bg: Hsla,
    pub user_bubble: Hsla,
    pub border: Hsla,
    pub border_strong: Hsla,
    pub hairline: Hsla,
    pub hairline_soft: Hsla,
    pub floating_edge: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub accent: Hsla,
    pub accent_soft: Hsla,
    pub accent_hover: Hsla,
    pub accent_pressed: Hsla,
    pub accent_ink: Hsla,
    pub active_fg: Hsla,
    pub active_bg: Hsla,
    pub pending_fg: Hsla,
    pub pending_bg: Hsla,
    pub failed_fg: Hsla,
    pub failed_bg: Hsla,
    pub radius: f32,
}

impl NachoPalette {
    pub fn separator(self) -> Hsla {
        self.hairline
    }
    pub fn ring(self) -> gpui::BoxShadow {
        gpui::BoxShadow::new(gpui::px(0.), gpui::px(0.), self.accent)
            .spread_radius(gpui::px(2.))
            .inset()
    }

    pub fn for_mode(mode: NachoThemeMode) -> Self {
        match mode {
            NachoThemeMode::Dark => Self::dark(),
            NachoThemeMode::Light => Self::light(),
        }
    }

    pub fn dark() -> Self {
        let mut out = Self {
            canvas: rgb(0x09090B).into(),
            panel: rgb(0x0E0F12).into(),
            card: rgb(0x141519).into(),
            control: rgb(0x141519).into(),
            hover: rgb(0x1C1E24).into(),
            pressed: rgb(0x24272F).into(),
            code_bg: rgb(0x0C0D10).into(),
            user_bubble: rgb(0x1B1D23).into(),
            border: rgb(0x22242B).into(),
            border_strong: rgb(0x343742).into(),
            hairline: gpui::transparent_black(),
            hairline_soft: gpui::transparent_black(),
            floating_edge: gpui::transparent_black(),
            text: rgb(0xF4F5F7).into(),
            muted: rgb(0x9498A4).into(),
            accent: rgb(0x5B76FF).into(),
            accent_soft: rgba(0x5B76FF24).into(),
            accent_hover: rgb(0x6F88FF).into(),
            accent_pressed: rgb(0x7D94FF).into(),
            accent_ink: rgb(0xFFFFFF).into(),
            active_fg: rgb(0x34D399).into(),
            active_bg: rgba(0x10B9811E).into(),
            pending_fg: rgb(0xFBBF24).into(),
            pending_bg: rgba(0xF59E0B1E).into(),
            failed_fg: rgb(0xF87171).into(),
            failed_bg: rgba(0xEF444422).into(),
            radius: 10.0,
        };
        out.derive_tokens();
        out
    }

    pub fn light() -> Self {
        let mut out = Self {
            canvas: rgb(0xFAFAFB).into(),
            panel: rgb(0xF4F4F6).into(),
            card: rgb(0xFFFFFF).into(),
            control: rgb(0xFFFFFF).into(),
            hover: rgb(0xECECEF).into(),
            pressed: rgb(0xE2E2E8).into(),
            code_bg: rgb(0xF2F2F5).into(),
            user_bubble: rgb(0xEBEBF0).into(),
            border: rgb(0xE4E4E8).into(),
            border_strong: rgb(0xCFCFD8).into(),
            hairline: gpui::transparent_black(),
            hairline_soft: gpui::transparent_black(),
            floating_edge: gpui::transparent_black(),
            text: rgb(0x18181B).into(),
            muted: rgb(0x6E6E78).into(),
            accent: rgb(0x3B5BDB).into(),
            accent_soft: rgba(0x3B5BDB1A).into(),
            accent_hover: rgb(0x4C6EF5).into(),
            accent_pressed: rgb(0x364FC7).into(),
            accent_ink: rgb(0xFFFFFF).into(),
            active_fg: rgb(0x059669).into(),
            active_bg: rgba(0x10B98118).into(),
            pending_fg: rgb(0xD97706).into(),
            pending_bg: rgba(0xF59E0B18).into(),
            failed_fg: rgb(0xDC2626).into(),
            failed_bg: rgba(0xEF44441A).into(),
            radius: 10.0,
        };
        out.derive_tokens();
        out
    }

    fn derive_tokens(&mut self) {
        self.hairline = with_alpha(self.text, 0.07);
        self.hairline_soft = with_alpha(self.text, 0.06);
        self.floating_edge = with_alpha(self.text, 0.08);
        self.border_strong = mix_srgb(self.border, self.text, 0.08);
        self.pressed = mix_srgb(self.hover, self.text, 0.045);
        self.control = mix_srgb(self.card, self.text, 0.045);
        self.accent_soft = with_alpha(self.accent, 0.10);
        self.accent_hover = mix_srgb(self.accent, self.text, 0.08);
        self.accent_pressed = mix_srgb(self.accent, self.text, 0.14);
        self.accent_ink = best_contrast_ink(self.accent);
        self.active_bg = with_alpha(self.active_fg, 0.14);
        self.pending_bg = with_alpha(self.pending_fg, 0.14);
        self.failed_bg = with_alpha(self.failed_fg, 0.14);
    }

    pub fn apply_patch(&self, patch: &ThemePatch) -> Self {
        let mut out = match patch.mode.as_deref().map(str::trim) {
            Some(m) if m.eq_ignore_ascii_case("light") => Self::light(),
            Some(m) if m.eq_ignore_ascii_case("dark") => Self::dark(),
            _ => *self,
        };
        apply_hex(&mut out.canvas, patch.canvas.as_deref());
        apply_hex(&mut out.card, patch.surface.as_deref());
        apply_hex(&mut out.panel, patch.panel.as_deref());
        apply_hex(&mut out.hover, patch.hover.as_deref());
        apply_hex(&mut out.code_bg, patch.code_bg.as_deref());
        apply_hex(&mut out.user_bubble, patch.user_bubble.as_deref());
        apply_hex(&mut out.border, patch.border.as_deref());
        apply_hex(&mut out.text, patch.text.as_deref());
        apply_hex(&mut out.muted, patch.muted.as_deref());
        apply_hex(&mut out.accent, patch.accent.as_deref());
        apply_hex(&mut out.active_fg, patch.success.as_deref());
        apply_hex(&mut out.pending_fg, patch.warning.as_deref());
        apply_hex(&mut out.failed_fg, patch.danger.as_deref());
        out.derive_tokens();
        if let Some(radius) = patch.radius {
            out.radius = f32::from(radius);
        }
        out
    }
}

pub fn parse_hex_color(raw: &str) -> Option<Hsla> {
    let hex = raw.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    Some(rgb(value).into())
}

pub fn hsla_to_hex(color: Hsla) -> String {
    let rgba: gpui::Rgba = color.into();
    let r = (rgba.r.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (rgba.g.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (rgba.b.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{r:02X}{g:02X}{b:02X}")
}

pub fn effective_theme_mode(base: NachoThemeMode, patch: &ThemePatch) -> NachoThemeMode {
    match patch.mode.as_deref().map(str::trim) {
        Some(m) if m.eq_ignore_ascii_case("light") => NachoThemeMode::Light,
        Some(m) if m.eq_ignore_ascii_case("dark") => NachoThemeMode::Dark,
        _ => base,
    }
}

static DISPLAY_SERIF: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
static UI_SANS: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
static UI_MONO: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

fn serif_family(names: &[String]) -> &'static str {
    [
        "Liberation Serif",
        "Noto Serif",
        "Source Serif 4",
        "DejaVu Serif",
        "Georgia",
        "Times New Roman",
        "FreeSerif",
    ]
    .into_iter()
    .find(|family| names.iter().any(|name| name.eq_ignore_ascii_case(family)))
    .unwrap_or("DejaVu Serif")
}

fn sans_family(names: &[String]) -> &'static str {
    [
        "IBM Plex Sans",
        "Inter",
        "Ubuntu",
        "Adwaita Sans",
        "Cantarell",
        "Noto Sans",
        "Liberation Sans",
        "DejaVu Sans",
        "FreeSans",
        "Arial",
        "Helvetica",
    ]
    .into_iter()
    .find(|family| names.iter().any(|name| name.eq_ignore_ascii_case(family)))
    .unwrap_or("DejaVu Sans")
}

fn mono_family(names: &[String]) -> &'static str {
    [
        "JetBrains Mono",
        "Noto Sans Mono",
        "Liberation Mono",
        "DejaVu Sans Mono",
        "Ubuntu Mono",
        "Fira Code",
        "IBM Plex Mono",
        "Lilex",
        "Hack",
        "FreeMono",
        "Courier New",
    ]
    .into_iter()
    .find(|family| names.iter().any(|name| name.eq_ignore_ascii_case(family)))
    .unwrap_or_else(|| sans_family(names))
}

pub fn display_serif() -> &'static str {
    DISPLAY_SERIF.get().copied().unwrap_or("Georgia")
}

#[cfg(target_os = "macos")]
pub(crate) fn ui_sans() -> &'static str {
    ".SystemUIFont"
}

#[cfg(target_os = "windows")]
pub(crate) fn ui_sans() -> &'static str {
    "Segoe UI"
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(crate) fn ui_sans() -> &'static str {
    UI_SANS.get().copied().unwrap_or("DejaVu Sans")
}

#[cfg(target_os = "macos")]
pub(crate) fn ui_mono() -> &'static str {
    "Menlo"
}

#[cfg(target_os = "windows")]
pub(crate) fn ui_mono() -> &'static str {
    "Cascadia Mono"
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(crate) fn ui_mono() -> &'static str {
    UI_MONO.get().copied().unwrap_or("DejaVu Sans Mono")
}

fn ensure_linux_fonts(cx: &App) {
    if cfg!(target_os = "linux")
        && (DISPLAY_SERIF.get().is_none() || UI_SANS.get().is_none() || UI_MONO.get().is_none())
    {
        let names = cx.text_system().all_font_names();
        let _ = DISPLAY_SERIF.set(serif_family(&names));
        let _ = UI_SANS.set(sans_family(&names));
        let _ = UI_MONO.set(mono_family(&names));
    }
}

pub fn apply_gpui_theme(mode: NachoThemeMode, cx: &mut App) {
    ensure_linux_fonts(cx);
    apply_gpui_theme_with_patch(mode, &ThemePatch::default(), cx);
}

pub fn apply_gpui_theme_with_patch(base_mode: NachoThemeMode, patch: &ThemePatch, cx: &mut App) {
    ensure_linux_fonts(cx);
    let mode = effective_theme_mode(base_mode, patch);
    let gpui_mode = match mode {
        NachoThemeMode::Dark => ThemeMode::Dark,
        NachoThemeMode::Light => ThemeMode::Light,
    };
    Theme::change(gpui_mode, None, cx);
    let palette = mode.palette().apply_patch(patch);
    Theme::update(cx, |theme| {
        theme.font_family = ui_sans().into();
        theme.mono_font_family = ui_mono().into();
        theme.colors.background = palette.canvas;
        theme.colors.foreground = palette.text;
        theme.colors.border = palette.hairline;
        theme.colors.input = palette.border;
        theme.colors.muted = palette.card;
        theme.colors.muted_foreground = palette.muted;
        theme.colors.primary = palette.accent;
        theme.colors.primary_hover = palette.accent_hover;
        theme.colors.primary_active = palette.accent_pressed;
        theme.colors.primary_foreground = palette.accent_ink;
        theme.colors.button_primary = palette.accent;
        theme.colors.button_primary_hover = palette.accent_hover;
        theme.colors.button_primary_active = palette.accent_pressed;
        theme.colors.button_primary_foreground = palette.accent_ink;
        theme.colors.secondary = palette.control;
        theme.colors.secondary_foreground = palette.text;
        theme.colors.secondary_hover = palette.hover;
        theme.colors.secondary_active = palette.pressed;
        theme.colors.button_secondary = palette.control;
        theme.colors.button_secondary_foreground = palette.text;
        theme.colors.button_secondary_hover = palette.hover;
        theme.colors.button_secondary_active = palette.pressed;
        theme.colors.accent = palette.hover;
        theme.colors.accent_foreground = palette.text;
        theme.colors.popover = palette.panel;
        theme.colors.popover_foreground = palette.text;
        theme.colors.list_hover = palette.hover;
        theme.colors.ring = palette.accent;
        theme.colors.sidebar = palette.panel;
        theme.colors.sidebar_border = palette.separator();
        theme.colors.switch = palette.muted;
        theme.colors.switch_thumb = palette.accent_ink;
        theme.scrollbar_mode = gpui_component::scroll::ScrollbarMode::Scrolling;
        theme.colors.scrollbar = gpui::transparent_black();
        theme.colors.scrollbar_thumb = with_alpha(palette.muted, 0.45);
        theme.colors.scrollbar_thumb_hover = with_alpha(palette.muted, 0.8);
        theme.colors.sidebar_foreground = palette.text;
    });
}

fn apply_hex(slot: &mut Hsla, raw: Option<&str>) {
    if let Some(color) = raw.and_then(parse_hex_color) {
        *slot = color;
    }
}

fn with_alpha(color: Hsla, a: f32) -> Hsla {
    Hsla { a, ..color }
}

fn mix_srgb(base: Hsla, target: Hsla, weight: f32) -> Hsla {
    let a: gpui::Rgba = base.into();
    let b: gpui::Rgba = target.into();
    let mix = |c0: f32, c1: f32| -> u32 {
        (((c0 + (c1 - c0) * weight).clamp(0.0, 1.0) * 255.0).round() as u32).min(255)
    };
    let r = mix(a.r, b.r);
    let g = mix(a.g, b.g);
    let bl = mix(a.b, b.b);
    rgb((r << 16) | (g << 8) | bl).into()
}

fn relative_luminance(color: Hsla) -> f64 {
    let c: gpui::Rgba = color.into();
    let linear = |v: f32| -> f64 {
        let ch = f64::from(v.clamp(0.0, 1.0));
        if ch <= 0.04045 {
            ch / 12.92
        } else {
            ((ch + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
}

fn contrast_ratio(a: Hsla, b: Hsla) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

pub(crate) fn best_contrast_ink(bg: Hsla) -> Hsla {
    let dark_ink: Hsla = rgb(0x171619).into();
    let light_ink: Hsla = rgb(0xFFFFFF).into();
    if contrast_ratio(dark_ink, bg) >= contrast_ratio(light_ink, bg) {
        dark_ink
    } else {
        light_ink
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_and_invalid_hex_colors() {
        let parsed = parse_hex_color("#1A2B3C");
        let expected: Hsla = rgb(0x1A2B3C).into();
        assert_eq!(parsed, Some(expected));
        assert_eq!(parse_hex_color("  #ff8800 "), Some(rgb(0xFF8800).into()));
        assert_eq!(parse_hex_color("1A2B3C"), None);
        assert_eq!(parse_hex_color("#123"), None);
        assert_eq!(parse_hex_color("#ZZZZZZ"), None);
    }

    #[test]
    fn applies_theme_patch_colors_mode_and_radius() {
        let base = NachoPalette::dark();
        let patch = ThemePatch {
            mode: Some("light".to_owned()),
            canvas: Some("#101112".to_owned()),
            surface: Some("#202122".to_owned()),
            panel: Some("#303132".to_owned()),
            hover: Some("#333435".to_owned()),
            code_bg: Some("#050507".to_owned()),
            user_bubble: Some("#252627".to_owned()),
            border: Some("#404142".to_owned()),
            text: Some("#EFEFEF".to_owned()),
            muted: Some("#888888".to_owned()),
            accent: Some("#3B82F6".to_owned()),
            success: Some("#22C55E".to_owned()),
            warning: Some("#EAB308".to_owned()),
            danger: Some("#EF4444".to_owned()),
            radius: Some(14),
        };
        let patched = base.apply_patch(&patch);

        assert_eq!(patched.canvas, rgb(0x101112).into());
        assert_eq!(patched.card, rgb(0x202122).into());
        assert_eq!(patched.panel, rgb(0x303132).into());
        assert_eq!(patched.hover, rgb(0x333435).into());
        assert_eq!(patched.code_bg, rgb(0x050507).into());
        assert_eq!(patched.user_bubble, rgb(0x252627).into());
        assert_eq!(patched.border, rgb(0x404142).into());
        assert_eq!(patched.text, rgb(0xEFEFEF).into());
        assert_eq!(patched.muted, rgb(0x888888).into());
        assert_eq!(patched.accent, rgb(0x3B82F6).into());
        assert_eq!(patched.active_fg, rgb(0x22C55E).into());
        assert_eq!(patched.pending_fg, rgb(0xEAB308).into());
        assert_eq!(patched.failed_fg, rgb(0xEF4444).into());
        assert_eq!(patched.radius, 14.0);
    }

    #[test]
    fn converts_hsla_to_hex_roundtrip() {
        let dark_text: Hsla = rgb(0xF4F5F7).into();
        let light_text: Hsla = rgb(0x18181B).into();
        assert_eq!(hsla_to_hex(dark_text), "#F4F5F7");
        assert_eq!(hsla_to_hex(light_text), "#18181B");
    }

    #[test]
    fn mode_override_switches_base_without_mutating_unpatched_dark() {
        let dark = NachoPalette::dark();
        let light_patch = ThemePatch {
            mode: Some("light".to_owned()),
            ..Default::default()
        };
        let patched = dark.apply_patch(&light_patch);
        assert_eq!(patched, NachoPalette::light());
    }

    #[test]
    fn platform_fonts_are_non_empty_and_linux_probing_avoids_generic_fallbacks() {
        let sans = ui_sans();
        let mono = ui_mono();
        assert!(!sans.trim().is_empty());
        assert!(!mono.trim().is_empty());
        assert_ne!(mono, "monospace");
        #[cfg(target_os = "macos")]
        {
            assert_eq!(sans, ".SystemUIFont");
            assert_eq!(mono, "Menlo");
        }
        #[cfg(target_os = "windows")]
        {
            assert_eq!(sans, "Segoe UI");
            assert_eq!(mono, "Cascadia Mono");
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            assert_ne!(sans, ".SystemUIFont");
        }
        let installed = vec!["Noto Sans".to_owned(), "Liberation Mono".to_owned()];
        assert_eq!(sans_family(&installed), "Noto Sans");
        assert_eq!(mono_family(&installed), "Liberation Mono");
        let sans_only = vec!["DejaVu Sans".to_owned()];
        assert_eq!(mono_family(&sans_only), "DejaVu Sans");
    }
}
