const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn spinner_glyph(frame: usize) -> &'static str {
    SPINNER_FRAMES[frame % SPINNER_FRAMES.len()]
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
    match name {
        "sparkles" => "✦",
        "cpu" | "server" | "hard-drive" => "⚙",
        "terminal" => "$",
        "zap" | "bolt" => "⚡",
        "flame" => "▲",
        "heart" => "♥",
        "clock" | "history" => "◷",
        "sliders-horizontal" | "settings" => "☰",
        "palette" => "◈",
        "wrench" => "⚒",
        "layers" => "▤",
        "layout-grid" => "⊞",
        "bar-chart-2" | "bar-chart" => "▥",
        "check" | "check-circle" => "✓",
        "x" | "x-circle" => "×",
        "plus" | "square-pen" | "message-square-plus" => "+",
        "trash-2" | "trash" => "⌫",
        "refresh-cw" | "rotate-cw" => "↻",
        "panel-left" | "sidebar" => "◧",
        "panel-right" => "◨",
        "folder" | "folder-open" => "▸",
        "file" | "file-text" | "file-code" => "▪",
        "file-diff" => "±",
        "git-branch" | "git-fork" => "⎇",
        "bot" => "◉",
        "users" | "user" => "◎",
        "eye" => "◐",
        "search" => "⌕",
        "globe" => "⊕",
        "copy" => "❐",
        "link" | "external-link" => "↗",
        "plug" | "puzzle" => "❖",
        "shield" | "lock" | "key-round" => "⛨",
        "monitor" | "laptop" => "▭",
        "arrow-up" => "↑",
        "arrow-down" => "↓",
        "arrow-left" => "←",
        "arrow-right" => "→",
        "chevron-right" => "▸",
        "chevron-down" => "▾",
        "chevron-up" => "▴",
        "chevron-left" => "◂",
        "square" => "■",
        "play" => "▶",
        "pause" => "‖",
        "pin" => "★",
        "star" => "★",
        "paperclip" | "image" => "◫",
        "log-out" => "↪",
        "download" => "⬇",
        "upload" => "⬆",
        "message-square" => "◌",
        "alert-triangle" | "alert-circle" => "!",
        "info" => "i",
        _ => display_glyph(name),
    }
}

fn display_glyph(name: &str) -> &'static str {
    match name {
        "undo-2" => "↶",
        "circle" => "○",
        "circle-dot" => "◉",
        "square-check" => "☑",
        "circle-alert" | "triangle-alert" => "!",
        "message-circle" => "◌",
        "git-pull-request" => "⑂",
        "file-pen" | "pencil" => "✎",
        "shield-off" => "◇",
        "maximize" | "minimize" => "⛶",
        "compass" => "◈",
        "sun" => "☀",
        "moon" => "☾",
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
}
