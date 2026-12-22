use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::theme::Palette;

pub fn render_lines(content: &str, width: u16, palette: &Palette) -> Vec<Line<'static>> {
    let max_w = usize::from(width.max(1));
    let mut out = Vec::new();
    let mut in_code = false;
    for raw in content.lines() {
        let trimmed = raw.trim_start();
        if trimmed.starts_with("```") {
            in_code = !in_code;
            if in_code {
                let lang = trimmed.trim_start_matches('`').trim();
                let header = if lang.is_empty() {
                    "─── code ───".to_owned()
                } else {
                    format!("─── {lang} ───")
                };
                out.push(Line::from(Span::styled(
                    truncate(&header, max_w),
                    Style::default().fg(palette.muted),
                )));
            }
            continue;
        }
        if in_code {
            push_code_line(&mut out, raw, max_w, palette);
        } else if trimmed.is_empty() {
            out.push(Line::default());
        } else {
            push_prose_line(&mut out, raw, max_w, palette);
        }
    }
    if out.is_empty() {
        out.push(Line::default());
    }
    out
}

pub fn count_wrapped_lines(text: &str, width: u16) -> u16 {
    let max_w = usize::from(width.max(1));
    let mut total = 0usize;
    for line in text.split('\n') {
        total += wrap_plain(line, max_w).len().max(1);
    }
    u16::try_from(total.max(1)).unwrap_or(u16::MAX)
}

pub fn wrap_plain(text: &str, max_w: usize) -> Vec<String> {
    if text.is_empty() {
        return vec![String::new()];
    }
    let width = max_w.max(1);
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut cur_w = 0usize;
    for word in text.split_inclusive(' ') {
        let w = UnicodeWidthStr::width(word);
        if cur_w > 0 && cur_w + w > width {
            lines.push(current.trim_end().to_owned());
            current.clear();
            cur_w = 0;
        }
        if w > width {
            push_long_word(&mut lines, &mut current, &mut cur_w, word, width);
        } else {
            current.push_str(word);
            cur_w += w;
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current.trim_end().to_owned());
    }
    lines
}

fn push_long_word(
    lines: &mut Vec<String>,
    current: &mut String,
    cur_w: &mut usize,
    word: &str,
    width: usize,
) {
    for grapheme in word.graphemes(true) {
        let cw = grapheme.width();
        if *cur_w > 0 && *cur_w + cw > width {
            lines.push(std::mem::take(current));
            *cur_w = 0;
        }
        current.push_str(grapheme);
        *cur_w += cw;
    }
}

fn push_code_line(out: &mut Vec<Line<'static>>, raw: &str, max_w: usize, palette: &Palette) {
    let code_style = Style::default().fg(palette.text).bg(palette.code_bg);
    let bar_style = Style::default().fg(palette.border).bg(palette.code_bg);
    let body_w = max_w.saturating_sub(2).max(1);
    for seg in wrap_plain(raw, body_w) {
        out.push(Line::from(vec![
            Span::styled("│ ", bar_style),
            Span::styled(seg, code_style),
        ]));
    }
}

fn push_prose_line(out: &mut Vec<Line<'static>>, raw: &str, max_w: usize, palette: &Palette) {
    let trimmed = raw.trim_start();
    if let Some(heading) = strip_heading(trimmed) {
        let style = Style::default()
            .fg(palette.accent)
            .add_modifier(Modifier::BOLD);
        for seg in wrap_plain(heading, max_w) {
            out.push(Line::from(Span::styled(seg, style)));
        }
        return;
    }
    if let Some(quote) = trimmed.strip_prefix("> ") {
        let bar = Span::styled("▎ ", Style::default().fg(palette.accent));
        let style = Style::default()
            .fg(palette.muted)
            .add_modifier(Modifier::ITALIC);
        for seg in wrap_plain(quote, max_w.saturating_sub(2).max(1)) {
            out.push(Line::from(vec![bar.clone(), Span::styled(seg, style)]));
        }
        return;
    }
    let (prefix, body) = split_list_prefix(trimmed);
    let body_w = max_w.saturating_sub(UnicodeWidthStr::width(prefix)).max(1);
    for (idx, seg) in wrap_plain(body, body_w).into_iter().enumerate() {
        let mut spans = Vec::new();
        if !prefix.is_empty() {
            let lead = if idx == 0 {
                prefix.to_owned()
            } else {
                " ".repeat(UnicodeWidthStr::width(prefix))
            };
            spans.push(Span::styled(lead, Style::default().fg(palette.accent)));
        }
        spans.extend(parse_inline_spans(&seg, palette));
        out.push(Line::from(spans));
    }
}

fn strip_heading(trimmed: &str) -> Option<&str> {
    let hashes = trimmed.bytes().take_while(|b| *b == b'#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    trimmed[hashes..].strip_prefix(' ')
}

fn split_list_prefix(trimmed: &str) -> (&'static str, &str) {
    if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
    {
        return ("• ", rest);
    }
    ("", trimmed)
}

fn parse_inline_spans(text: &str, palette: &Palette) -> Vec<Span<'static>> {
    let base = Style::default().fg(palette.text);
    let code_style = Style::default().fg(palette.accent).bg(palette.code_bg);
    let bold_style = base.add_modifier(Modifier::BOLD);
    let mut spans = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let next_code = rest.find('`');
        let next_bold = rest.find("**");
        match pick_token(next_code, next_bold) {
            Some((pos, TokenKind::Code)) => {
                push_plain(&mut spans, &rest[..pos], base);
                let after = &rest[pos + 1..];
                if let Some(end) = after.find('`') {
                    spans.push(Span::styled(after[..end].to_owned(), code_style));
                    rest = &after[end + 1..];
                } else {
                    push_plain(&mut spans, &rest[pos..], base);
                    break;
                }
            }
            Some((pos, TokenKind::Bold)) => {
                push_plain(&mut spans, &rest[..pos], base);
                let after = &rest[pos + 2..];
                if let Some(end) = after.find("**") {
                    spans.push(Span::styled(after[..end].to_owned(), bold_style));
                    rest = &after[end + 2..];
                } else {
                    push_plain(&mut spans, &rest[pos..], base);
                    break;
                }
            }
            None => {
                push_plain(&mut spans, rest, base);
                break;
            }
        }
    }
    spans
}

enum TokenKind {
    Code,
    Bold,
}

fn pick_token(code: Option<usize>, bold: Option<usize>) -> Option<(usize, TokenKind)> {
    match (code, bold) {
        (Some(c), Some(b)) if c <= b => Some((c, TokenKind::Code)),
        (Some(_), Some(b)) => Some((b, TokenKind::Bold)),
        (Some(c), None) => Some((c, TokenKind::Code)),
        (None, Some(b)) => Some((b, TokenKind::Bold)),
        (None, None) => None,
    }
}

fn push_plain(spans: &mut Vec<Span<'static>>, text: &str, style: Style) {
    if !text.is_empty() {
        spans.push(Span::styled(text.to_owned(), style));
    }
}

pub fn truncate(text: &str, max_w: usize) -> String {
    if UnicodeWidthStr::width(text) <= max_w {
        return text.to_owned();
    }
    if max_w <= 1 {
        return "…".to_owned();
    }
    let mut out = String::new();
    let mut w = 0usize;
    for grapheme in text.graphemes(true) {
        let cw = grapheme.width();
        if w + cw + 1 > max_w {
            break;
        }
        out.push_str(grapheme);
        w += cw;
    }
    out.push('…');
    out
}
