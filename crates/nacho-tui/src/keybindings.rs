use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use nacho_contracts::ui::{KeybindingScope, UiKeybinding};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedChord {
    pub key: String,
    pub mask: u8,
}

const MOD_CMD: u8 = 1 << 0;
const MOD_CTRL: u8 = 1 << 1;
const MOD_ALT: u8 = 1 << 2;
const MOD_SHIFT: u8 = 1 << 3;
const MOD_META: u8 = 1 << 4;

pub fn parse_chord(chord: &str) -> Option<ParsedChord> {
    let mut mask = 0u8;
    let mut key = None;
    for raw in chord.split('+') {
        let token = raw.trim().to_ascii_lowercase();
        if token.is_empty() {
            continue;
        }
        match token.as_str() {
            "cmd" | "primary" | "mod" => mask |= MOD_CMD,
            "ctrl" | "control" => mask |= MOD_CTRL,
            "alt" | "option" => mask |= MOD_ALT,
            "shift" => mask |= MOD_SHIFT,
            "meta" | "super" => mask |= MOD_META,
            other => key = Some(normalize_key(other)),
        }
    }
    Some(ParsedChord { key: key?, mask })
}

fn normalize_key(token: &str) -> String {
    match token {
        "esc" => "escape".to_owned(),
        "return" => "enter".to_owned(),
        "spacebar" => "space".to_owned(),
        "arrowleft" => "left".to_owned(),
        "arrowright" => "right".to_owned(),
        "arrowup" => "up".to_owned(),
        "arrowdown" => "down".to_owned(),
        other => other.to_owned(),
    }
}

pub fn key_name(code: KeyCode) -> Option<String> {
    match code {
        KeyCode::Char(' ') => Some("space".to_owned()),
        KeyCode::Char(ch) => Some(ch.to_ascii_lowercase().to_string()),
        KeyCode::Enter => Some("enter".to_owned()),
        KeyCode::Esc => Some("escape".to_owned()),
        KeyCode::Backspace => Some("backspace".to_owned()),
        KeyCode::Delete => Some("delete".to_owned()),
        KeyCode::Tab | KeyCode::BackTab => Some("tab".to_owned()),
        KeyCode::Left => Some("left".to_owned()),
        KeyCode::Right => Some("right".to_owned()),
        KeyCode::Up => Some("up".to_owned()),
        KeyCode::Down => Some("down".to_owned()),
        KeyCode::Home => Some("home".to_owned()),
        KeyCode::End => Some("end".to_owned()),
        KeyCode::PageUp => Some("pageup".to_owned()),
        KeyCode::PageDown => Some("pagedown".to_owned()),
        KeyCode::F(n) => Some(format!("f{n}")),
        _ => None,
    }
}

fn modifiers_match(mask: u8, mods: KeyModifiers, code: KeyCode) -> bool {
    let want_cmd = (mask & MOD_CMD) != 0;
    let want_ctrl = (mask & MOD_CTRL) != 0;
    let want_alt = (mask & MOD_ALT) != 0;
    let want_shift = (mask & MOD_SHIFT) != 0;
    let want_meta = (mask & MOD_META) != 0;
    let has_ctrl = mods.contains(KeyModifiers::CONTROL);
    let has_super = mods.contains(KeyModifiers::SUPER);
    let has_alt = mods.contains(KeyModifiers::ALT);
    let has_shift = mods.contains(KeyModifiers::SHIFT) || matches!(code, KeyCode::BackTab);
    let primary_ok = if want_cmd {
        has_ctrl || has_super
    } else {
        has_ctrl == want_ctrl && has_super == want_meta
    };
    let shift_ok = match code {
        KeyCode::Char(c) if !c.is_ascii_alphabetic() && !want_shift => true,
        _ => has_shift == want_shift,
    };
    primary_ok && has_alt == want_alt && shift_ok
}

pub fn match_keybinding(
    bindings: &[UiKeybinding],
    event: KeyEvent,
    input_focused: bool,
) -> Option<&UiKeybinding> {
    let key = key_name(event.code)?;
    bindings.iter().find(|binding| {
        if input_focused && binding.scope == KeybindingScope::OutsideInputs {
            return false;
        }
        parse_chord(&binding.chord).is_some_and(|parsed| {
            parsed.key == key && modifiers_match(parsed.mask, event.modifiers, event.code)
        })
    })
}
