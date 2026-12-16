use nacho_contracts::ui::{
    ActionMatch, Align, Axis, BorderSide, ButtonVariant, ExitKind, ExitMotion, Justify, NodeStyle,
    SurfaceBg, TextSize, UiNode, UiTone,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::CloudflareConfig;
use crate::manifest::{ID, SERVICE};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkerUpdatePhase {
    #[default]
    Idle,
    Updating,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WorkerUpdateState {
    #[serde(default)]
    pub phase: WorkerUpdatePhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed_required_api: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}

pub(crate) fn render_sidebar_strip(
    config: &CloudflareConfig,
    state: &WorkerUpdateState,
    required_api: u32,
) -> Option<UiNode> {
    let card = match state.phase {
        WorkerUpdatePhase::Updating => render_updating_card(state.message.as_deref()),
        WorkerUpdatePhase::Failed => render_failed_card(state.message.as_deref()),
        WorkerUpdatePhase::Succeeded => render_succeeded_card(config.worker_api),
        WorkerUpdatePhase::Idle => {
            if !can_show_outdated(config, state, required_api) {
                return None;
            }
            render_outdated_card(config)
        }
    };
    Some(boxed(
        NodeStyle {
            key: Some("cf-worker-update-strip".to_owned()),
            axis: Axis::Vertical,
            padding_x: Some(8),
            padding_y: Some(6),
            exit: Some(Box::new(ExitMotion {
                kind: ExitKind::SlideUp,
                duration_ms: 180,
                collapse: true,
                on: vec![ActionMatch {
                    service: SERVICE.to_owned(),
                    action_id: "dismiss_worker_update".to_owned(),
                }],
            })),
            ..NodeStyle::default()
        },
        vec![card],
    ))
}

pub(crate) fn render_compact_strip(
    config: &CloudflareConfig,
    state: &WorkerUpdateState,
    required_api: u32,
) -> Option<UiNode> {
    let inner = match state.phase {
        WorkerUpdatePhase::Updating => UiNode::Spinner {
            label: None,
            size: Some(14),
        },
        WorkerUpdatePhase::Failed => compact_failed_button(state.message.as_deref()),
        WorkerUpdatePhase::Succeeded => UiNode::Icon {
            name: "check-circle".to_owned(),
            size: Some(15),
            tone: UiTone::Success,
            color: None,
        },
        WorkerUpdatePhase::Idle => {
            if !can_show_outdated(config, state, required_api) {
                return None;
            }
            compact_outdated_button(config)
        }
    };
    Some(boxed(
        NodeStyle {
            axis: Axis::Vertical,
            padding_y: Some(4),
            align: Some(Align::Center),
            ..NodeStyle::default()
        },
        vec![inner],
    ))
}

fn can_show_outdated(
    config: &CloudflareConfig,
    state: &WorkerUpdateState,
    required_api: u32,
) -> bool {
    config.available.is_some() && state.dismissed_required_api != Some(required_api)
}

fn render_updating_card(message: Option<&str>) -> UiNode {
    let label = message
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("Updating worker…");
    strip_card(vec![UiNode::Spinner {
        label: Some(label.to_owned()),
        size: Some(14),
    }])
}

fn render_outdated_card(config: &CloudflareConfig) -> UiNode {
    let subtitle = version_subtitle(config);
    let update_btn = strip_action_btn(StripBtn {
        id: "cf-sidebar-worker-update".to_owned(),
        label: "Update",
        icon: "upload",
        variant: ButtonVariant::Primary,
        action_id: "update_worker",
    });
    let dismiss_btn = dismiss_button("cf-sidebar-worker-dismiss".to_owned());
    strip_card(vec![
        top_line("Cloud worker update", UiTone::Accent, dismiss_btn),
        bottom_line(&subtitle, update_btn),
    ])
}

fn render_failed_card(message: Option<&str>) -> UiNode {
    let subtitle = message
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or("Try updating again");
    let retry_btn = strip_action_btn(StripBtn {
        id: "cf-sidebar-worker-retry".to_owned(),
        label: "Retry",
        icon: "refresh-cw",
        variant: ButtonVariant::Secondary,
        action_id: "update_worker",
    });
    let dismiss_btn = dismiss_button("cf-sidebar-worker-dismiss-error".to_owned());
    strip_card(vec![
        top_line("Cloud worker update failed", UiTone::Danger, dismiss_btn),
        bottom_line(subtitle, retry_btn),
    ])
}

fn render_succeeded_card(required_api: u32) -> UiNode {
    strip_card(vec![boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(6),
            align: Some(Align::Center),
            ..NodeStyle::default()
        },
        vec![
            UiNode::StatusDot {
                tone: UiTone::Success,
                size: Some(6),
            },
            bold("Cloud worker updated", TextSize::Xs, UiTone::Success),
            text(format!("v{required_api}"), TextSize::Xs, UiTone::Muted),
        ],
    )])
}

fn compact_outdated_button(config: &CloudflareConfig) -> UiNode {
    let tooltip = format!(
        "Update Cloud worker ({})",
        version_subtitle(config)
    );
    UiNode::ActionButton {
        id: "cf-rail-worker-update".to_owned(),
        label: None,
        icon: Some("upload".to_owned()),
        tooltip: Some(tooltip),
        variant: ButtonVariant::Icon,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "update_worker".to_owned(),
        payload: json!({}),
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

fn compact_failed_button(message: Option<&str>) -> UiNode {
    let tooltip = format!(
        "Retry Cloud worker update: {}",
        message.unwrap_or("failed")
    );
    UiNode::ActionButton {
        id: "cf-rail-worker-retry".to_owned(),
        label: None,
        icon: Some("alert-circle".to_owned()),
        tooltip: Some(tooltip),
        variant: ButtonVariant::Icon,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "update_worker".to_owned(),
        payload: json!({}),
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

fn version_subtitle(config: &CloudflareConfig) -> String {
    if let Some(target) = &config.available && config.worker_api > 0 {
        if config.worker_api == target.worker_api {
            return format!("API {} · build {}", target.worker_api, target.sequence);
        }
        format!("v{} → v{}", config.worker_api, target.worker_api)
    } else {
        "Newer Nacho runtime available".to_owned()
    }
}

fn top_line(title: &str, dot_tone: UiTone, dismiss_btn: UiNode) -> UiNode {
    let left = boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(6),
            align: Some(Align::Center),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            UiNode::StatusDot {
                tone: dot_tone,
                size: Some(6),
            },
            bold(title, TextSize::Xs, UiTone::Default),
        ],
    );
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(4),
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            ..NodeStyle::default()
        },
        vec![left, dismiss_btn],
    )
}

fn bottom_line(subtitle: &str, primary_btn: UiNode) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(8),
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            ..NodeStyle::default()
        },
        vec![
            boxed(
                NodeStyle {
                    flex_grow: Some(1),
                    ..NodeStyle::default()
                },
                vec![text(subtitle, TextSize::Xs, UiTone::Muted)],
            ),
            primary_btn,
        ],
    )
}

fn strip_card(children: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(6),
            padding_x: Some(10),
            padding_y: Some(8),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            radius: Some(8),
            ..NodeStyle::default()
        },
        children,
    )
}

struct StripBtn<'a> {
    id: String,
    label: &'a str,
    icon: &'a str,
    variant: ButtonVariant,
    action_id: &'a str,
}

fn strip_action_btn(spec: StripBtn<'_>) -> UiNode {
    UiNode::ActionButton {
        id: spec.id,
        label: Some(spec.label.to_owned()),
        icon: Some(spec.icon.to_owned()),
        tooltip: None,
        variant: spec.variant,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: spec.action_id.to_owned(),
        payload: Value::Null,
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

fn dismiss_button(id: String) -> UiNode {
    UiNode::ActionButton {
        id,
        label: None,
        icon: Some("x".to_owned()),
        tooltip: Some("Dismiss".to_owned()),
        variant: ButtonVariant::Ghost,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "dismiss_worker_update".to_owned(),
        payload: Value::Null,
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

fn boxed(style: NodeStyle, children: Vec<UiNode>) -> UiNode {
    UiNode::Box { style, children }
}

fn text(value: impl Into<String>, size: TextSize, tone: UiTone) -> UiNode {
    UiNode::RichText {
        value: value.into(),
        size,
        tone,
        bold: false,
        mono: false,
        truncate: false,
        color: None,
        size_px: None,
        weight: None,
    }
}

fn bold(value: impl Into<String>, size: TextSize, tone: UiTone) -> UiNode {
    UiNode::RichText {
        value: value.into(),
        size,
        tone,
        bold: true,
        mono: false,
        truncate: false,
        color: None,
        size_px: None,
        weight: None,
    }
}
