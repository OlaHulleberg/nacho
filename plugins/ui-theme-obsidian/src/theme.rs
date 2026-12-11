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
        canvas: Some("#121317".to_owned()),
        panel: Some("#0F1014".to_owned()),
        surface: Some("#1C1D23".to_owned()),
        hover: Some("#252730".to_owned()),
        code_bg: Some("#15161B".to_owned()),
        user_bubble: Some("#23242C".to_owned()),
        border: Some("#2C2D34".to_owned()),
        text: Some("#F5F1E9".to_owned()),
        muted: Some("#B4B3BC".to_owned()),
        accent: Some("#EF9869".to_owned()),
        success: Some("#80D5A6".to_owned()),
        warning: Some("#FBBF24".to_owned()),
        danger: Some("#FFA59C".to_owned()),
        radius: Some(10),
    }
}

fn light() -> ThemePatch {
    ThemePatch {
        mode: Some("light".to_owned()),
        canvas: Some("#FDFCF9".to_owned()),
        panel: Some("#F5F3EE".to_owned()),
        surface: Some("#FFFEFA".to_owned()),
        hover: Some("#ECE8DF".to_owned()),
        code_bg: Some("#F4F1EA".to_owned()),
        user_bubble: Some("#F1EDE5".to_owned()),
        border: Some("#E6E2D9".to_owned()),
        text: Some("#282622".to_owned()),
        muted: Some("#68655F".to_owned()),
        accent: Some("#C95326".to_owned()),
        success: Some("#26714E".to_owned()),
        warning: Some("#B4690E".to_owned()),
        danger: Some("#AD3F3D".to_owned()),
        radius: Some(10),
    }
}