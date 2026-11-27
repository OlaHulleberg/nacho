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
        canvas: Some("#0B0C0F".to_owned()),
        panel: Some("#0F1116".to_owned()),
        surface: Some("#14161D".to_owned()),
        hover: Some("#1C1F29".to_owned()),
        code_bg: Some("#08090C".to_owned()),
        user_bubble: Some("#1A1D27".to_owned()),
        border: Some("#21242E".to_owned()),
        text: Some("#F1F3F7".to_owned()),
        muted: Some("#828899".to_owned()),
        accent: Some("#F58220".to_owned()),
        success: Some("#22C55E".to_owned()),
        warning: Some("#F59E0B".to_owned()),
        danger: Some("#EF4444".to_owned()),
        radius: Some(10),
    }
}

fn light() -> ThemePatch {
    ThemePatch {
        mode: Some("light".to_owned()),
        canvas: Some("#FBFAF8".to_owned()),
        panel: Some("#F4F3F0".to_owned()),
        surface: Some("#FFFFFF".to_owned()),
        hover: Some("#ECEAE4".to_owned()),
        code_bg: Some("#F2F0EB".to_owned()),
        user_bubble: Some("#EFECE6".to_owned()),
        border: Some("#E5E2DA".to_owned()),
        text: Some("#16171B".to_owned()),
        muted: Some("#6E717C".to_owned()),
        accent: Some("#E8730C".to_owned()),
        success: Some("#16A34A".to_owned()),
        warning: Some("#D97706".to_owned()),
        danger: Some("#DC2626".to_owned()),
        radius: Some(10),
    }
}