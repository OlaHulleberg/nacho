use gpui::Modifiers;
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

fn modifiers_match(mask: u8, mods: Modifiers) -> bool {
    let want_cmd = (mask & MOD_CMD) != 0;
    let want_ctrl = (mask & MOD_CTRL) != 0;
    let want_alt = (mask & MOD_ALT) != 0;
    let want_shift = (mask & MOD_SHIFT) != 0;
    let want_meta = (mask & MOD_META) != 0;
    let primary_pressed = mods.platform || mods.control;
    let primary_ok = if want_cmd {
        primary_pressed
    } else {
        mods.control == want_ctrl && mods.platform == want_meta
    };
    primary_ok && mods.alt == want_alt && mods.shift == want_shift
}

pub fn match_keybinding<'a>(
    bindings: &'a [UiKeybinding],
    key: &str,
    mods: Modifiers,
    input_focused: bool,
) -> Option<&'a UiKeybinding> {
    let normalized = normalize_key(&key.to_ascii_lowercase());
    bindings.iter().find(|binding| {
        if input_focused && binding.scope == KeybindingScope::OutsideInputs {
            return false;
        }
        parse_chord(&binding.chord)
            .is_some_and(|parsed| parsed.key == normalized && modifiers_match(parsed.mask, mods))
    })
}
