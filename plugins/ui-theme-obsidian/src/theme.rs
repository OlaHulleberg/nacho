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
        panel: Some("#0F0F13".to_owned()),
        surface: Some("#16161C".to_owned()),
        hover: Some("#1E1E26".to_owned()),
        code_bg: Some("#050507".to_owned()),
        user_bubble: Some("#1C1C24".to_owned()),
        border: Some("#20202A".to_owned()),
        text: Some("#ECECF1".to_owned()),
        muted: Some("#808093".to_owned()),
        accent: Some("#F58220".to_owned()),
        success: Some("#34D399".to_owned()),
        warning: Some("#FBBF24".to_owned()),
        danger: Some("#FB7185".to_owned()),
        radius: Some(10),
    }
}

fn light() -> ThemePatch {
    ThemePatch {
        mode: Some("light".to_owned()),
        canvas: Some("#FAF9F7".to_owned()),
        panel: Some("#F2F0EC".to_owned()),
        surface: Some("#FFFFFF".to_owned()),
        hover: Some("#E8E4DC".to_owned()),
        code_bg: Some("#EFECE6".to_owned()),
        user_bubble: Some("#EDE9E2".to_owned()),
        border: Some("#E3DED5".to_owned()),
        text: Some("#17171B".to_owned()),
        muted: Some("#6E6E7C".to_owned()),
        accent: Some("#E6700E".to_owned()),
        success: Some("#059669".to_owned()),
        warning: Some("#D97706".to_owned()),
        danger: Some("#E11D48".to_owned()),
        radius: Some(10),
    }
}
