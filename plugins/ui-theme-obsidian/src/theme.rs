use nacho_contracts::ui::{SetThemePatchReq, ThemePatch};

use crate::manifest::ID;
use crate::state::mode_is_light;

pub(crate) const PRIORITY: i32 = 0;

pub(crate) fn request(mode: &str) -> SetThemePatchReq {
    SetThemePatchReq {
        plugin_id: ID.to_owned(),
        priority: PRIORITY,
        patch: if mode_is_light(mode) { light() } else { dark() },
    }
}

fn dark() -> ThemePatch {
    ThemePatch {
        mode: Some("dark".to_owned()),
        canvas: Some("#000000".to_owned()),
        panel: Some("#0A0A0B".to_owned()),
        surface: Some("#111113".to_owned()),
        hover: Some("#191A1D".to_owned()),
        code_bg: Some("#0B0B0D".to_owned()),
        user_bubble: Some("#1B1B1F".to_owned()),
        border: Some("#1F1F23".to_owned()),
        text: Some("#F3F4F6".to_owned()),
        muted: Some("#9A9AA2".to_owned()),
        accent: Some("#5271FF".to_owned()),
        success: Some("#34D399".to_owned()),
        warning: Some("#FBBF24".to_owned()),
        danger: Some("#F87171".to_owned()),
        radius: Some(10),
    }
}

fn light() -> ThemePatch {
    ThemePatch {
        mode: Some("light".to_owned()),
        canvas: Some("#FCFCFC".to_owned()),
        panel: Some("#F7F7F8".to_owned()),
        surface: Some("#FFFFFF".to_owned()),
        hover: Some("#EFEFF1".to_owned()),
        code_bg: Some("#F4F4F5".to_owned()),
        user_bubble: Some("#ECECEF".to_owned()),
        border: Some("#E4E4E7".to_owned()),
        text: Some("#18181B".to_owned()),
        muted: Some("#71717A".to_owned()),
        accent: Some("#3B5BDB".to_owned()),
        success: Some("#059669".to_owned()),
        warning: Some("#D97706".to_owned()),
        danger: Some("#DC2626".to_owned()),
        radius: Some(10),
    }
}