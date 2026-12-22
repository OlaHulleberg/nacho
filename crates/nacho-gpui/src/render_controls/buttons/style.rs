use gpui::{
    BoxShadow, Div, Hsla, InteractiveElement as _, Stateful, StatefulInteractiveElement as _,
    Styled as _, px,
};
use nacho_contracts::ui::ButtonVariant;

use crate::theme::{NachoPalette, best_contrast_ink};

pub(crate) const BUTTON_SIZE: f32 = 32.;

#[derive(Clone, Copy)]
pub(in crate::render_controls) struct ButtonStyle {
    pub bg: Hsla,
    pub hover_bg: Hsla,
    pub pressed_bg: Hsla,
    pub fg: Hsla,
    pub icon_fg: Hsla,
    pub hover_fg: Hsla,
    ring: Hsla,
    raised: bool,
}

impl ButtonStyle {
    pub fn new(variant: ButtonVariant, palette: NachoPalette) -> Self {
        let quiet = Self {
            bg: gpui::transparent_black(),
            hover_bg: palette.hover,
            pressed_bg: palette.pressed,
            fg: palette.muted,
            icon_fg: palette.muted,
            hover_fg: palette.text,
            ring: palette.accent,
            raised: false,
        };
        match variant {
            ButtonVariant::Primary
            | ButtonVariant::SplitPrimary
            | ButtonVariant::SplitMenu
            | ButtonVariant::CircleSend => Self::solid(
                palette.accent,
                palette.accent_hover,
                palette.accent_pressed,
                palette.accent_ink,
            ),
            ButtonVariant::CircleStop => Self::solid(
                palette.failed_fg,
                palette.failed_fg.blend(palette.text.opacity(0.08)),
                palette.failed_fg.blend(palette.text.opacity(0.14)),
                best_contrast_ink(palette.failed_fg),
            ),
            ButtonVariant::Secondary => Self {
                bg: palette.control,
                hover_bg: palette.control.blend(palette.text.opacity(0.06)),
                pressed_bg: palette.control.blend(palette.text.opacity(0.11)),
                fg: palette.text,
                raised: true,
                ..quiet
            },
            ButtonVariant::Danger => Self {
                bg: palette.failed_bg,
                hover_bg: palette.failed_fg.opacity(0.24),
                pressed_bg: palette.failed_fg.opacity(0.34),
                fg: palette.failed_fg,
                icon_fg: palette.failed_fg,
                hover_fg: palette.failed_fg,
                ..quiet
            },
            ButtonVariant::Ghost | ButtonVariant::Icon | ButtonVariant::CompactIcon => quiet,
        }
    }

    fn solid(bg: Hsla, hover_bg: Hsla, pressed_bg: Hsla, ink: Hsla) -> Self {
        Self {
            bg,
            hover_bg,
            pressed_bg,
            fg: ink,
            icon_fg: ink,
            hover_fg: ink,
            ring: ink,
            raised: true,
        }
    }

    pub fn interactive(self, mut el: Stateful<Div>) -> Stateful<Div> {
        if self.raised {
            el = el.shadow(vec![
                BoxShadow::new(px(0.), px(1.), gpui::white().opacity(0.10)).inset(),
                BoxShadow::new(px(0.), px(1.), gpui::black().opacity(0.12)).blur_radius(px(2.)),
            ]);
        }
        let ring = BoxShadow::new(px(0.), px(0.), self.ring)
            .spread_radius(px(2.))
            .inset();
        el.cursor_pointer()
            .focusable()
            .tab_stop(true)
            .focus_visible(move |s| s.shadow(vec![ring]))
            .active(move |s| s.bg(self.pressed_bg).shadow(Vec::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nacho_contracts::ui::ThemePatch;

    #[test]
    fn filled_buttons_use_their_ink_for_keyboard_focus() {
        for palette in [NachoPalette::dark(), NachoPalette::light()] {
            for variant in [
                ButtonVariant::Primary,
                ButtonVariant::SplitPrimary,
                ButtonVariant::SplitMenu,
                ButtonVariant::CircleSend,
                ButtonVariant::CircleStop,
            ] {
                let style = ButtonStyle::new(variant, palette);
                assert_eq!(style.ring, style.fg);
                assert_ne!(style.ring, style.bg);
            }
        }
    }

    #[test]
    fn stop_ink_depends_on_danger_not_accent() {
        let palette = NachoPalette::dark().apply_patch(&ThemePatch {
            danger: Some("#FFFFFF".into()),
            accent: Some("#000000".into()),
            ..Default::default()
        });
        let stop = ButtonStyle::new(ButtonVariant::CircleStop, palette);
        assert_ne!(stop.icon_fg, palette.accent_ink);
        assert_eq!(stop.bg, palette.failed_fg);
    }
}
