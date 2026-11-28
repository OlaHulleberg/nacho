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
        canvas: Some("#09090B".to_owned()),
        panel: Some("#0E0F12".to_owned()),
        surface: Some("#141519".to_owned()),
        hover: Some("#1C1E24".to_owned()),
        code_bg: Some("#0C0D10".to_owned()),
        user_bubble: Some("#1B1D23".to_owned()),
        border: Some("#22242B".to_owned()),
        text: Some("#F4F5F7".to_owned()),
        muted: Some("#9498A4".to_owned()),
        accent: Some("#5B76FF".to_owned()),
        success: Some("#34D399".to_owned()),
        warning: Some("#FBBF24".to_owned()),
        danger: Some("#F87171".to_owned()),
        radius: Some(10),
    }
}

fn light() -> ThemePatch {
    ThemePatch {
        mode: Some("light".to_owned()),
        canvas: Some("#FAFAFB".to_owned()),
        panel: Some("#F4F4F6".to_owned()),
        surface: Some("#FFFFFF".to_owned()),
        hover: Some("#ECECEF".to_owned()),
        code_bg: Some("#F2F2F5".to_owned()),
        user_bubble: Some("#EBEBF0".to_owned()),
        border: Some("#E4E4E8".to_owned()),
        text: Some("#18181B".to_owned()),
        muted: Some("#6E6E78".to_owned()),
        accent: Some("#3B5BDB".to_owned()),
        success: Some("#059669".to_owned()),
        warning: Some("#D97706".to_owned()),
        danger: Some("#DC2626".to_owned()),
        radius: Some(10),
    }
}