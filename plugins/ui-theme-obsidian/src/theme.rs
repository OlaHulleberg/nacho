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
        canvas: Some("#090A0D".to_owned()),
        panel: Some("#0E1015".to_owned()),
        surface: Some("#13161C".to_owned()),
        hover: Some("#1B1F28".to_owned()),
        code_bg: Some("#07080B".to_owned()),
        user_bubble: Some("#181C26".to_owned()),
        border: Some("#1E222B".to_owned()),
        text: Some("#F2F4F8".to_owned()),
        muted: Some("#848B98".to_owned()),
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
        canvas: Some("#FAFAF8".to_owned()),
        panel: Some("#F3F2EF".to_owned()),
        surface: Some("#FFFFFF".to_owned()),
        hover: Some("#EAE8E2".to_owned()),
        code_bg: Some("#F0EEE8".to_owned()),
        user_bubble: Some("#EDEAE3".to_owned()),
        border: Some("#E1DED6".to_owned()),
        text: Some("#17181C".to_owned()),
        muted: Some("#6C6F78".to_owned()),
        accent: Some("#E8730C".to_owned()),
        success: Some("#16A34A".to_owned()),
        warning: Some("#D97706".to_owned()),
        danger: Some("#DC2626".to_owned()),
        radius: Some(10),
    }
}