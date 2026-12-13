use crate::theme;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const SOFT_FILL: f64 = 0.14;
const PRESSED_DANGER: f64 = 0.34;
const WEB_FOCUS: f64 = 0.72;
const WEB_PLACEHOLDER: f64 = 0.85;

#[derive(Clone, Copy, Debug)]
struct Rgb([f64; 3]);

impl Rgb {
    fn parse(hex: &str) -> TestResult<Self> {
        let digits = hex.strip_prefix('#').ok_or("expected hex color")?;
        assert_eq!(digits.len(), 6);
        let [_, r, g, b] = u32::from_str_radix(digits, 16)?.to_be_bytes();
        Ok(Self([r, g, b].map(f64::from)))
    }

    fn over(self, background: Self, opacity: f64) -> Self {
        Self(std::array::from_fn(|i| {
            (self.0[i] * opacity + background.0[i] * (1.0 - opacity)).round()
        }))
    }

    fn accent_ink(self) -> TestResult<Self> {
        let [r, g, b] = self.0;
        let lightness = (r.min(g).min(b) + r.max(g).max(b)) / 510.0;
        Self::parse(if lightness > 0.62 {
            "#171619"
        } else {
            "#FFFFFF"
        })
    }

    fn luminance(self) -> f64 {
        let [r, g, b] = self.0.map(|byte| {
            let c = byte / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    fn assert_contrast(self, background: Self, minimum: f64) {
        let a = self.luminance();
        let b = background.luminance();
        let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
        assert!(
            ratio >= minimum,
            "{self:?} on {background:?} is {ratio:.3}:1, need {minimum}:1"
        );
    }
}

fn color(token: &Option<String>) -> TestResult<Rgb> {
    Rgb::parse(token.as_deref().ok_or("missing theme color")?)
}

#[test]
fn labels_and_badges_contrast_on_neutral_and_tinted_surfaces() -> TestResult {
    for mode in ["light", "dark"] {
        let p = theme::request(mode).patch;
        for base in [
            &p.canvas,
            &p.panel,
            &p.surface,
            &p.hover,
            &p.code_bg,
            &p.user_bubble,
        ] {
            let background = color(base)?;
            for ink in [
                &p.text, &p.muted, &p.accent, &p.warning, &p.success, &p.danger,
            ] {
                color(ink)?.assert_contrast(background, 4.5);
            }
            for tone in [&p.accent, &p.warning, &p.success, &p.danger] {
                let ink = color(tone)?;
                ink.assert_contrast(ink.over(background, SOFT_FILL), 4.5);
            }
        }
    }
    Ok(())
}

#[test]
fn field_edges_placeholders_and_focus_remain_visible() -> TestResult {
    for mode in ["light", "dark"] {
        let p = theme::request(mode).patch;
        for base in [&p.canvas, &p.panel, &p.surface, &p.code_bg] {
            let background = color(base)?;
            color(&p.border)?.assert_contrast(background, 3.0);
            color(&p.accent)?
                .over(background, WEB_FOCUS)
                .assert_contrast(background, 3.0);
            color(&p.muted)?
                .over(background, WEB_PLACEHOLDER)
                .assert_contrast(background, 4.5);
        }
    }
    Ok(())
}

#[test]
fn primary_and_pressed_danger_buttons_keep_legible_labels() -> TestResult {
    for mode in ["light", "dark"] {
        let p = theme::request(mode).patch;
        let accent = color(&p.accent)?;
        accent.accent_ink()?.assert_contrast(accent, 4.5);
        let danger = color(&p.danger)?;
        for base in [&p.canvas, &p.panel, &p.surface] {
            danger.assert_contrast(danger.over(color(base)?, PRESSED_DANGER), 4.5);
        }
    }
    Ok(())
}
