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

#[cfg(target_os = "linux")]
pub fn install(text: &gpui::TextSystem) {
    let bytes = include_bytes!("../../../../assets/fonts/NachoColorEmoji.ttf");
    if let Err(err) = text.add_fonts(vec![std::borrow::Cow::Borrowed(bytes)]) {
        eprintln!("failed to load emoji font: {err}");
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use gpui::{FontRun, RenderGlyphParams, TextSystem, font, px};

    #[test]
    fn shapes_and_rasterizes_color_emoji_in_mixed_text() -> gpui::Result<()> {
        let platform = gpui_platform::current_platform(true);
        let engine = platform.text_system();
        let text = TextSystem::new(engine.clone());
        install(&text);
        let names = text.all_font_names();
        assert!(names.iter().any(|name| name == FAMILY));
        let sans = crate::theme::sans_family(&names);
        let mono = crate::theme::mono_family(&names);
        for mut primary in [font(sans), font(sans).bold(), font(mono)] {
            primary.fallbacks = Some(fallbacks());
            let font_id = text.resolve_font(&primary);
            for emoji in ["🚀", "👍🏽", "👩‍💻", "🇳🇴"] {
                check_fallback(engine.as_ref(), font_id, emoji)?;
            }
            for emoji in ["😀", "❤️"] {
                if engine
                    .glyph_for_char(font_id, emoji.chars().next().unwrap())
                    .is_none()
                {
                    check_fallback(engine.as_ref(), font_id, emoji)?;
                }
            }
        }
        Ok(())
    }

    fn check_fallback(
        engine: &dyn gpui::PlatformTextSystem,
        font_id: gpui::FontId,
        emoji: &str,
    ) -> gpui::Result<()> {
        let mixed = format!("m{emoji}1");
        let run = FontRun {
            font_id,
            len: mixed.len(),
        };
        let line = engine.layout_line(&mixed, px(16.), &[run]);
        let glyphs: Vec<_> = line
            .runs
            .iter()
            .flat_map(|run| run.glyphs.iter().map(|glyph| (run.font_id, glyph)))
            .collect();
        assert_eq!(glyphs.len(), 3, "{mixed}: {glyphs:?}");
        assert_eq!(glyphs[0].0, font_id);
        assert_eq!(glyphs[2].0, font_id);
        let (id, glyph) = glyphs[1];
        assert!(glyph.is_emoji && glyph.id.0 != 0, "{mixed}: {glyph:?}");
        let params = RenderGlyphParams {
            font_id: id,
            glyph_id: glyph.id,
            font_size: px(16.),
            subpixel_variant: Default::default(),
            scale_factor: 1.,
            is_emoji: glyph.is_emoji,
            subpixel_rendering: false,
            dilation: 0,
        };
        let bounds = engine.glyph_raster_bounds(&params)?;
        let (_, pixels) = engine.rasterize_glyph(&params, bounds)?;
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[3] != 0 && p[0] != p[2])
        );
        Ok(())
    }
}
