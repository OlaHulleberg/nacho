const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn spinner_glyph(frame: usize) -> &'static str {
    SPINNER_FRAMES[frame % SPINNER_FRAMES.len()]
}

pub fn button_glyph(
    variant: nacho_contracts::ui::ButtonVariant,
    icon: Option<&str>,
) -> Option<&str> {
    use nacho_contracts::ui::ButtonVariant;
    icon.or(match variant {
        ButtonVariant::CircleSend => Some("arrow-up"),
        ButtonVariant::CircleStop => Some("square"),
        _ => None,
    })
    .map(glyph)
}

fn svg_glyph(name: &str) -> Option<&str> {
    let svg = name.strip_prefix("svg:").unwrap_or(name).trim();
    if !svg.starts_with("<svg") || !svg.contains("data-glyph") {
        return None;
    }
    let document = roxmltree::Document::parse(svg).ok()?;
    let attr = document.root_element().attribute_node("data-glyph")?;
    let glyph = svg.get(attr.range_value())?;
    let ch = glyph.chars().next()?;
    (ch.len_utf8() == glyph.len()
        && !ch.is_whitespace()
        && unicode_width::UnicodeWidthChar::width(ch) == Some(1))
    .then_some(glyph)
}

pub fn glyph(name: &str) -> &str {
    if name.starts_with("svg:") || name.starts_with('<') {
        return svg_glyph(name).unwrap_or("◆");
    }
    named_glyph(name)
}

fn named_glyph(name: &str) -> &str {
    match name {
        "sparkles" => "*",
        "cpu" | "server" | "hard-drive" => "#",
        "terminal" => "$",
        "zap" | "bolt" => "Z",
        "flame" => "F",
        "heart" => "H",
        "clock" | "history" => "T",
        "sliders-horizontal" | "settings" => "=",
        "palette" => "P",
        "wrench" => "W",
        "layers" => "L",
        "layout-grid" => "G",
        "bar-chart-2" | "bar-chart" => "%",
        "check" | "check-circle" => "V",
        "x" | "x-circle" => "x",
        "plus" | "square-pen" | "message-square-plus" => "+",
        "trash-2" | "trash" => "D",
        "refresh-cw" | "rotate-cw" => "R",
        "panel-left" | "sidebar" => "[",
        "panel-right" => "]",
        "folder" | "folder-open" => "d",
        "file" | "file-text" | "file-code" => "f",
        "file-diff" => "=",
        "git-branch" | "git-fork" => "Y",
        "bot" => "B",
        "users" | "user" => "U",
        "eye" => "e",
        "search" => "/",
        "globe" => "@",
        "copy" => "c",
        "link" | "external-link" => ">",
        "plug" | "puzzle" => "p",
        "shield" | "lock" | "key-round" => "S",
        "monitor" | "laptop" => "M",
        _ => media_glyph(name),
    }
}

fn media_glyph(name: &str) -> &str {
    match name {
        "arrow-up" => "^",
        "arrow-down" => "v",
        "arrow-left" => "<",
        "arrow-right" => ">",
        "chevron-right" => "▸",
        "chevron-down" => "▾",
        "chevron-up" => "▴",
        "chevron-left" => "◂",
        "square" => "■",
        "play" => ">",
        "pause" => "=",
        "pin" => "*",
        "star" => "*",
        "paperclip" | "image" => "A",
        "log-out" => "<",
        "log-in" => ">",
        "download" => "v",
        "upload" => "^",
        "message-square" => "m",
        "alert-triangle" | "alert-circle" => "!",
        "info" => "i",
        _ => display_glyph(name),
    }
}

fn display_glyph(name: &str) -> &'static str {
    match name {
        "circle" => "o",
        "circle-dot" => "O",
        "square-check" => "V",
        "circle-alert" | "triangle-alert" => "!",
        "circle-x" => "x",
        "message-circle" => "m",
        "git-pull-request" => "P",
        "file-pen" | "pencil" => "p",
        "shield-off" => "s",
        "maximize" | "minimize" => "M",
        "compass" => "C",
        "sun" => "O",
        "moon" => "(",
        "undo-2" => "U",
        _ => "•",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_svg_can_supply_one_visible_terminal_cell() {
        assert_eq!(glyph(r#"<svg data-glyph="λ"/>"#), "λ");
        assert_eq!(glyph("svg:<svg data-glyph='+'/>"), "+");
        for value in ["", " ", "ab", "界", "\u{1b}", "\u{200b}"] {
            assert_eq!(glyph(&format!(r#"<svg data-glyph="{value}"/>"#)), "◆");
        }
        assert_eq!(glyph("<svg><path data-glyph='x'/></svg>"), "◆");
        assert_eq!(glyph("<svg/>"), "◆");
    }

    const PORTABLE_ICONS: &[&str] = &[
        "sparkles",
        "cpu",
        "terminal",
        "zap",
        "flame",
        "heart",
        "clock",
        "settings",
        "palette",
        "wrench",
        "layers",
        "layout-grid",
        "bar-chart",
        "check",
        "x",
        "plus",
        "trash",
        "refresh-cw",
        "panel-left",
        "panel-right",
        "folder",
        "file",
        "file-diff",
        "git-branch",
        "bot",
        "user",
        "eye",
        "search",
        "globe",
        "copy",
        "link",
        "plug",
        "shield",
        "monitor",
        "arrow-up",
        "arrow-down",
        "arrow-left",
        "arrow-right",
        "chevron-right",
        "chevron-down",
        "chevron-up",
        "chevron-left",
        "square",
        "play",
        "pause",
        "pin",
        "paperclip",
        "log-out",
        "log-in",
        "download",
        "upload",
        "message-square",
        "alert-triangle",
        "info",
        "circle",
        "square-check",
        "git-pull-request",
        "pencil",
        "maximize",
        "sun",
        "moon",
        "undo-2",
    ];

    #[test]
    fn builtin_icons_stay_single_cell_and_portable() {
        for &name in PORTABLE_ICONS {
            let mark = glyph(name);
            let ch = mark.chars().next().unwrap_or('\0');
            assert_eq!(ch.len_utf8(), mark.len(), "{name}");
            assert_eq!(
                unicode_width::UnicodeWidthChar::width(ch),
                Some(1),
                "{name}"
            );
            assert!(
                ch.is_ascii() || matches!(ch, '▸' | '▾' | '▴' | '◂' | '■' | '•'),
                "{name}: {ch:?}"
            );
        }
    }
}
