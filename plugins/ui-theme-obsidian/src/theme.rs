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
        canvas: Some("#19191B".to_owned()),
        panel: Some("#141416".to_owned()),
        surface: Some("#242426".to_owned()),
        hover: Some("#303033".to_owned()),
        code_bg: Some("#1F1F22".to_owned()),
        user_bubble: Some("#2C2B2E".to_owned()),
        border: Some("#707078".to_owned()),
        text: Some("#F2F1EF".to_owned()),
        muted: Some("#ADADB4".to_owned()),
        accent: Some("#F0A77C".to_owned()),
        success: Some("#80D5A6".to_owned()),
        warning: Some("#F4C676".to_owned()),
        danger: Some("#FFDBD6".to_owned()),
        radius: Some(10),
    }
}

fn light() -> ThemePatch {
    ThemePatch {
        mode: Some("light".to_owned()),
        canvas: Some("#F9F9F8".to_owned()),
        panel: Some("#F1F1F0".to_owned()),
        surface: Some("#FFFFFF".to_owned()),
        hover: Some("#E9E9E8".to_owned()),
        code_bg: Some("#F0F0F1".to_owned()),
        user_bubble: Some("#ECEBE9".to_owned()),
        border: Some("#82828B".to_owned()),
        text: Some("#222224".to_owned()),
        muted: Some("#53535A".to_owned()),
        accent: Some("#943D16".to_owned()),
        success: Some("#206445".to_owned()),
        warning: Some("#804900".to_owned()),
        danger: Some("#7D202A".to_owned()),
        radius: Some(10),
    }
}