use nacho_contracts::app_update::AvailableUpdate;

use nacho_contracts::ui::{
    Align, Axis, ButtonVariant, Justify, NodeStyle, TextSize, UiNode, UiTone,
};
use serde_json::json;

use super::{boxed, rich_text};
use crate::manifest::{ID, SETTINGS_SECTION_ID, UI_SERVICE, UI_SHELL_SERVICE};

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
    let label = "Update & Restart".to_owned();
    UiNode::ActionButton {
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

pub(crate) fn summary(count: usize, compact: bool) -> UiNode {
    let message = format!(
        "{count} update{} installed in the background",
        if count == 1 { "" } else { "s" }
    );
    let dismiss = UiNode::ActionButton {
        id: "dismiss-update-summary".into(),
        label: None,
        icon: Some(if compact { "check" } else { "x" }.into()),
        tooltip: Some(format!("Dismiss · {message}")),
        variant: ButtonVariant::CompactIcon,
        service: UI_SERVICE.into(),
        plugin_id: ID.into(),
        action_id: "dismiss_update_notice".into(),
        payload: json!({}),
        field_ids: vec![],
        disabled: false,
        loading: false,
    };
    if compact {
        return dock(true, vec![dismiss]);
    }
    let link = UiNode::Clickable {
        id: "background-update-history".into(),
        active: false,
        style: NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(8),
            flex_grow: Some(1),
            align: Some(Align::Center),
            ..Default::default()
        },
        service: UI_SHELL_SERVICE.into(),
        plugin_id: "nacho.ui.shell".into(),
        action_id: "set_view".into(),
        payload: json!({"view":"settings","tab":SETTINGS_SECTION_ID}),
        children: vec![
            UiNode::Icon {
                name: "check-circle".into(),
                size: Some(16),
                tone: UiTone::Success,
                color: None,
            },
            boxed(
                NodeStyle {
                    flex_grow: Some(1),
                    ..Default::default()
                },
                vec![rich_text(&message, TextSize::Xs, UiTone::Muted, false)],
            ),
        ],
        context_menu: vec![],
    };
    dock(false, vec![link, dismiss])
}
