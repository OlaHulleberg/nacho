use std::{env, fs, path::PathBuf};

use gpui::WindowButtonLayout;

pub(super) fn layout() -> Option<WindowButtonLayout> {
    let desktop = env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    if !desktop
        .split(':')
        .any(|name| name.eq_ignore_ascii_case("KDE"))
        && env::var_os("KDE_FULL_SESSION").is_none()
    {
        return None;
    }
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| std::env::home_dir().map(|home| home.join(".config")))?;
    parse(&fs::read_to_string(config.join("kwinrc")).ok()?)
}

fn parse(config: &str) -> Option<WindowButtonLayout> {
    let mut decoration = false;
    let (mut left, mut right) = (None, None);
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            decoration = line == "[org.kde.kdecoration2]";
        } else if decoration && let Some((key, value)) = line.split_once('=') {
            match key.trim() {
                "ButtonsOnLeft" => left = Some(value.trim()),
                "ButtonsOnRight" => right = Some(value.trim()),
                _ => {}
            }
        }
    }
    if left.is_none() && right.is_none() {
        return None;
    }
    let left = buttons(left.unwrap_or_default());
    let right = buttons(right.unwrap_or("IAX"));
    WindowButtonLayout::parse(&format!("{left}:{right}")).ok()
}

fn buttons(side: &str) -> String {
    side.chars()
        .filter_map(|button| match button {
            'X' => Some("close"),
            'I' => Some("minimize"),
            'A' => Some("maximize"),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::WindowButton::{Close, Maximize, Minimize};

    #[test]
    fn left_aligned_kde_controls_keep_their_order() {
        let config = "[org.kde.kdecoration2]\nButtonsOnLeft=XIA\nButtonsOnRight=\n";
        let layout = parse(config).unwrap();
        assert_eq!(layout.left, [Some(Close), Some(Minimize), Some(Maximize)]);
        assert_eq!(layout.right, [None; 3]);
    }

    #[test]
    fn split_controls_skip_unrelated_buttons_and_duplicates() {
        let config = "[org.kde.kdecoration2]\nButtonsOnLeft = M_X\nButtonsOnRight=HAIX\n[Other]\nButtonsOnLeft=I";
        let layout = parse(config).unwrap();
        assert_eq!(layout.left, [Some(Close), None, None]);
        assert_eq!(layout.right, [Some(Maximize), Some(Minimize), None]);
    }

    #[test]
    fn missing_and_explicitly_empty_sides_are_distinct() {
        assert_eq!(parse("[Other]\nButtonsOnLeft=XIA"), None);
        assert_eq!(
            parse("[org.kde.kdecoration2]\nButtonsOnLeft=MS"),
            Some(WindowButtonLayout::linux_default())
        );
        let hidden = parse("[org.kde.kdecoration2]\nButtonsOnRight=").unwrap();
        assert_eq!(hidden.left, [None; 3]);
        assert_eq!(hidden.right, [None; 3]);
    }
}
