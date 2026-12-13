use nacho_contracts::app_update::AvailableUpdate;
use nacho_contracts::managed_updates::ManagedUpdateNotice;
use nacho_contracts::ui::{
    Align, Axis, ButtonVariant, Justify, NodeStyle, TextSize, UiNode, UiTone,
};
use serde_json::json;

use super::{boxed, settings_link};
use crate::manifest::{ID, SETTINGS_SECTION_ID, UI_SERVICE};

pub(crate) fn dock(compact: bool, children: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            height: Some(44),
            padding_x: (!compact).then_some(10),
            gap: Some(4),
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            ..Default::default()
        },
        children,
    )
}

pub(crate) fn install(update: &AvailableUpdate, id: &str, compact: bool) -> UiNode {
    let label = format!("Install v{} & Restart", update.version);
    UiNode::ActionButton {
        id: id.into(),
        tooltip: Some(format!(
            "{label} Nacho · Current v{}",
            update.current_version
        )),
        label: (!compact).then_some(label),
        icon: Some("download".into()),
        variant: if compact {
            ButtonVariant::Icon
        } else {
            ButtonVariant::Primary
        },
        service: UI_SERVICE.into(),
        plugin_id: ID.into(),
        action_id: "install_update".into(),
        payload: json!({"version":update.version}),
        field_ids: vec![],
        disabled: false,
        loading: false,
    }
}

pub(crate) fn app(update: &AvailableUpdate, compact: bool) -> UiNode {
    if compact {
        return dock(
            true,
            vec![install(update, "app-updater-rail-install", true)],
        );
    }
    let dismiss = UiNode::ActionButton {
        id: "app-updater-sidebar-dismiss".into(),
        label: None,
        icon: Some("x".into()),
        tooltip: Some(format!("Dismiss v{} from sidebar", update.version)),
        variant: ButtonVariant::CompactIcon,
        service: UI_SERVICE.into(),
        plugin_id: ID.into(),
        action_id: "dismiss_banner".into(),
        payload: json!({"version":update.version}),
        field_ids: vec![],
        disabled: false,
        loading: false,
    };
    dock(
        false,
        vec![
            install(update, "app-updater-sidebar-install", false),
            dismiss,
        ],
    )
}

pub(crate) fn notice(notice: &ManagedUpdateNotice, compact: bool) -> UiNode {
    if notice.running {
        let mut children = vec![UiNode::Spinner {
            label: None,
            size: Some(16),
        }];
        if !compact {
            children.push(UiNode::RichText {
                value: notice.message.clone(),
                size: TextSize::Xs,
                tone: UiTone::Muted,
                bold: false,
                mono: false,
                truncate: true,
                color: None,
                size_px: None,
                weight: None,
            });
        }
        return dock(compact, children);
    }
    if compact {
        return dock(true, vec![super::managed::dismiss(notice, true)]);
    }
    let (label, icon) = if notice.warning {
        ("Review updates", "circle-alert")
    } else {
        ("Updates complete", "check")
    };
    let link = settings_link(
        "managed-update-result".into(),
        SETTINGS_SECTION_ID,
        label,
        icon,
        &notice.message,
    );
    dock(false, vec![link, super::managed::dismiss(notice, false)])
}
