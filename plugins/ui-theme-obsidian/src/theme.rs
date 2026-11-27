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
        canvas: Some("#111319".to_owned()),
        panel: Some("#0A0B0F".to_owned()),
        surface: Some("#171A23".to_owned()),
        hover: Some("#212532".to_owned()),
        code_bg: Some("#0D0F14".to_owned()),
        user_bubble: Some("#1E2230".to_owned()),
        border: Some("#242836".to_owned()),
        text: Some("#F3F4F8".to_owned()),
        muted: Some("#8890A4".to_owned()),
        accent: Some("#F58220".to_owned()),
        success: Some("#22C55E".to_owned()),
        warning: Some("#F59E0B".to_owned()),
        danger: Some("#EF4444".to_owned()),
        radius: Some(12),
    }
}

fn light() -> ThemePatch {
    ThemePatch {
        mode: Some("light".to_owned()),
        canvas: Some("#FFFFFF".to_owned()),
        panel: Some("#F3F2EE".to_owned()),
        surface: Some("#F8F7F4".to_owned()),
        hover: Some("#EAE8E1".to_owned()),
        code_bg: Some("#F1EFE9".to_owned()),
        user_bubble: Some("#EFECE6".to_owned()),
        border: Some("#E5E2D9".to_owned()),
        text: Some("#16171C".to_owned()),
        muted: Some("#6B6F7B".to_owned()),
        accent: Some("#E8730C".to_owned()),
        success: Some("#16A34A".to_owned()),
        warning: Some("#D97706".to_owned()),
        danger: Some("#DC2626".to_owned()),
        radius: Some(12),
    }
}