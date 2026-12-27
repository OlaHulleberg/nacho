use nacho_contracts::app_update::AvailableUpdate;

use nacho_contracts::ui::{
    ActionMatch, Align, Axis, ButtonVariant, ExitKind, ExitMotion, Justify, NodeStyle, TextSize,
    UiNode, UiTone,
};
use serde_json::json;

use super::boxed;
use crate::manifest::{ID, UI_SERVICE};

pub(crate) fn dock(compact: bool, children: Vec<UiNode>) -> UiNode {
    dock_with_exit(compact, None, None, children)
}

fn dock_with_exit(
    compact: bool,
    key: Option<&str>,
    dismiss_action: Option<&str>,
    children: Vec<UiNode>,
) -> UiNode {
    let exit = dismiss_action.map(|action_id| {
        Box::new(ExitMotion {
            kind: ExitKind::SlideUp,
            duration_ms: 180,
            collapse: true,
            on: vec![ActionMatch {
                service: UI_SERVICE.into(),
                action_id: action_id.into(),
            }],
        })
    });
    boxed(
        NodeStyle {
            key: key.map(str::to_owned),
            axis: Axis::Horizontal,
            height: Some(44),
            padding_x: (!compact).then_some(10),
            gap: Some(4),
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            exit,
            ..Default::default()
        },
        children,
    )
}

pub(crate) fn install(update: &AvailableUpdate, id: &str, compact: bool, android: bool) -> UiNode {
    let label = if android {
        "Install update"
    } else {
        "Update & Restart"
    }
    .to_owned();
    UiNode::ActionButton {
        hold_menu: Vec::new(),
        id: id.into(),
        tooltip: Some(format!(
            "{label} · v{} → v{}",
            update.current_version, update.version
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

pub(crate) fn app(update: &AvailableUpdate, compact: bool, android: bool) -> UiNode {
    if compact {
        return dock(
            true,
            vec![install(update, "app-updater-rail-install", true, android)],
        );
    }
    let dismiss = UiNode::ActionButton {
        hold_menu: Vec::new(),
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
    dock_with_exit(
        false,
        Some("app-updater-strip"),
        Some("dismiss_banner"),
        vec![
            install(update, "app-updater-sidebar-install", false, android),
            dismiss,
        ],
    )
}

pub(crate) fn progress(message: &str, compact: bool) -> UiNode {
    let mut children = vec![UiNode::Spinner {
        label: None,
        size: Some(16),
    }];
    if !compact {
        children.push(UiNode::RichText {
            value: message.into(),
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
    dock(compact, children)
}
