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
