use nacho_contracts::ui::{SurfaceBg, ThemePatch, UiTone};
use ratatui::style::Color;

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub canvas: Color,
    pub surface: Color,
    pub panel: Color,
    pub hover: Color,
    pub code_bg: Color,
    pub user_bubble: Color,
    pub border: Color,
    pub text: Color,
    pub muted: Color,
    pub accent: Color,
    pub accent_soft: Color,
    pub success: Color,
    pub success_soft: Color,
    pub warning: Color,
    pub warning_soft: Color,
    pub danger: Color,
    pub danger_soft: Color,
    pub is_light: bool,
}

impl Palette {
    pub fn from_patch(patch: &ThemePatch) -> Self {
        let is_light = patch
            .mode
            .as_deref()
            .is_some_and(|mode| mode.eq_ignore_ascii_case("light"));
        let mut palette = if is_light { Self::light() } else { Self::dark() };
        apply_hex(&mut palette.canvas, patch.canvas.as_deref());
        apply_hex(&mut palette.surface, patch.surface.as_deref());
        apply_hex(&mut palette.panel, patch.panel.as_deref());
        apply_hex(&mut palette.hover, patch.hover.as_deref());
        apply_hex(&mut palette.code_bg, patch.code_bg.as_deref());
        apply_hex(&mut palette.user_bubble, patch.user_bubble.as_deref());
        apply_hex(&mut palette.border, patch.border.as_deref());
        apply_hex(&mut palette.text, patch.text.as_deref());
        apply_hex(&mut palette.muted, patch.muted.as_deref());
        apply_hex(&mut palette.accent, patch.accent.as_deref());
        apply_hex(&mut palette.success, patch.success.as_deref());
        apply_hex(&mut palette.warning, patch.warning.as_deref());
        apply_hex(&mut palette.danger, patch.danger.as_deref());
        palette.accent_soft = blend(palette.accent, palette.surface, 22);
        palette.success_soft = blend(palette.success, palette.surface, 22);
        palette.warning_soft = blend(palette.warning, palette.surface, 22);
        palette.danger_soft = blend(palette.danger, palette.surface, 22);
        palette
    }

    pub fn dark() -> Self {
        let surface = Color::Rgb(20, 22, 29);
        let accent = Color::Rgb(249, 115, 22);
        let success = Color::Rgb(34, 197, 94);
        let warning = Color::Rgb(245, 158, 11);
        let danger = Color::Rgb(239, 68, 68);
        Self {
            canvas: Color::Rgb(14, 15, 19),
            surface,
            panel: Color::Rgb(18, 20, 26),
            hover: Color::Rgb(30, 34, 45),
            code_bg: Color::Rgb(11, 13, 17),
            user_bubble: Color::Rgb(29, 34, 48),
            border: Color::Rgb(42, 47, 61),
            text: Color::Rgb(242, 244, 248),
            muted: Color::Rgb(142, 149, 165),
            accent,
            accent_soft: blend(accent, surface, 22),
            success,
            success_soft: blend(success, surface, 22),
            warning,
            warning_soft: blend(warning, surface, 22),
            danger,
            danger_soft: blend(danger, surface, 22),
            is_light: false,
        }
    }

    pub fn light() -> Self {
        let surface = Color::Rgb(255, 255, 255);
        let accent = Color::Rgb(234, 88, 12);
        let success = Color::Rgb(22, 163, 74);
        let warning = Color::Rgb(217, 119, 6);
        let danger = Color::Rgb(220, 38, 38);
        Self {
            canvas: Color::Rgb(247, 248, 250),
            surface,
            panel: Color::Rgb(240, 242, 246),
            hover: Color::Rgb(229, 232, 239),
            code_bg: Color::Rgb(236, 239, 244),
            user_bubble: Color::Rgb(226, 232, 245),
            border: Color::Rgb(203, 210, 222),
            text: Color::Rgb(17, 24, 39),
            muted: Color::Rgb(100, 110, 128),
            accent,
            accent_soft: blend(accent, surface, 18),
            success,
            success_soft: blend(success, surface, 18),
            warning,
            warning_soft: blend(warning, surface, 18),
            danger,
            danger_soft: blend(danger, surface, 18),
            is_light: true,
        }
    }

    pub fn tone(&self, tone: UiTone) -> Color {
        match tone {
            UiTone::Default => self.text,
            UiTone::Accent => self.accent,
            UiTone::Muted => self.muted,
            UiTone::Success => self.success,
            UiTone::Warning => self.warning,
            UiTone::Danger => self.danger,
        }
    }

    pub fn surface_bg(&self, bg: SurfaceBg) -> Option<Color> {
        match bg {
            SurfaceBg::Transparent => None,
            SurfaceBg::Canvas => Some(self.canvas),
            SurfaceBg::Panel => Some(self.panel),
            SurfaceBg::Card => Some(self.surface),
            SurfaceBg::Hover => Some(self.hover),
            SurfaceBg::Code => Some(self.code_bg),
            SurfaceBg::Accent => Some(self.accent),
            SurfaceBg::AccentSoft => Some(self.accent_soft),
            SurfaceBg::SuccessSoft => Some(self.success_soft),
            SurfaceBg::WarningSoft => Some(self.warning_soft),
            SurfaceBg::DangerSoft => Some(self.danger_soft),
            SurfaceBg::UserBubble => Some(self.user_bubble),
        }
    }

    pub fn contrast_on_accent(&self) -> Color {
        contrast_ink(self.accent)
    }
}

pub fn contrast_ink(fill: Color) -> Color {
    let Color::Rgb(r, g, b) = fill else {
        return Color::Reset;
    };
    let linear = |byte: u8| {
        let c = f64::from(byte) / 255.;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    let luma = 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b);
    if (luma + 0.05) / 0.05 >= 1.05 / (luma + 0.05) {
        Color::Rgb(0, 0, 0)
    } else {
        Color::Rgb(255, 255, 255)
    }
}

pub fn parse_hex_color(raw: &str) -> Option<Color> {
    let hex = raw.trim().strip_prefix('#')?;
    match hex.len() {
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            Some(Color::Rgb(r, g, b))
        }
        6 | 8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some(Color::Rgb(r, g, b))
        }
        _ => None,
    }
}

fn apply_hex(slot: &mut Color, raw: Option<&str>) {
    if let Some(color) = raw.and_then(parse_hex_color) {
        *slot = color;
    }
}

fn blend(fg: Color, bg: Color, alpha_pct: u16) -> Color {
    let (Color::Rgb(fr, fg_c, fb), Color::Rgb(br, bg_c, bb)) = (fg, bg) else {
        return bg;
    };
    let a = alpha_pct.min(100);
    let inv = 100 - a;
    let r = ((u16::from(fr) * a + u16::from(br) * inv) / 100) as u8;
    let g = ((u16::from(fg_c) * a + u16::from(bg_c) * inv) / 100) as u8;
    let b = ((u16::from(fb) * a + u16::from(bb) * inv) / 100) as u8;
    Color::Rgb(r, g, b)
}
