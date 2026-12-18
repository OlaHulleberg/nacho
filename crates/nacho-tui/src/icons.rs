const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn spinner_glyph(frame: usize) -> &'static str {
    SPINNER_FRAMES[frame % SPINNER_FRAMES.len()]
}

pub fn glyph(name: &str) -> &'static str {
    if name.starts_with("svg:") || name.starts_with('<') {
        return "◆";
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
