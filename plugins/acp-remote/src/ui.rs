use nacho_contracts::acp_remote::{
    AcpActionButton, AcpConfigField, AcpHarnessProfile, AcpHostDescriptor, AcpHostReadiness,
    ListAcpRemoteRes,
};
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde_json::{Value, json};

use crate::manifest::{ID, UI_SERVICE};

const IDLE_STEPS: [(u64, &str); 4] = [
    (60, "1m"),
    (300, "5m"),
    (600, "10m"),
    (1800, "30m"),
];

struct Btn<'a> {
    id: String,
    label: String,
    icon: &'a str,
    variant: ButtonVariant,
    service: &'a str,
    plugin_id: &'a str,
    action_id: &'a str,
    payload: Value,
    field_ids: Vec<String>,
}

impl<'a> Btn<'a> {
    fn ui(id: impl Into<String>, label: impl Into<String>, action_id: &'a str) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: "sliders",
            variant: ButtonVariant::Secondary,
            service: UI_SERVICE,
            plugin_id: ID,
            action_id,
            payload: Value::Null,
            field_ids: Vec::new(),
        }
    }

    fn target(mut self, service: &'a str, plugin_id: &'a str) -> Self {
        self.service = service;
        self.plugin_id = plugin_id;
        self
    }

    fn icon(mut self, icon: &'a str) -> Self {
        self.icon = icon;
        self
    }

    fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    fn payload(mut self, payload: Value) -> Self {
        self.payload = payload;
        self
    }

    fn fields(mut self, field_ids: Vec<String>) -> Self {
        self.field_ids = field_ids;
        self
    }

    fn build(self) -> UiNode {
        UiNode::ActionButton {
            hold_menu: Vec::new(),
            id: self.id,
            label: Some(self.label),
            icon: Some(self.icon.to_owned()),
            tooltip: None,
            variant: self.variant,
            service: self.service.to_owned(),
            plugin_id: self.plugin_id.to_owned(),
            action_id: self.action_id.to_owned(),
            payload: self.payload,
            field_ids: self.field_ids,
            disabled: false,
            loading: false,
        }
    }
}

pub(crate) fn render_settings_page(snapshot: &ListAcpRemoteRes) -> UiNode {
    let mut children = vec![
        header_row(),
        idle_and_mcp_card(snapshot),
        harnesses_card(snapshot),
    ];
    for host in &snapshot.hosts {
        children.push(host_card(host, &snapshot.active_host_id));
    }
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(16),
            ..NodeStyle::default()
        },
        children,
    )
}

fn header_row() -> UiNode {
    let title_col = boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(4),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            bold("ACP Remote Agents", TextSize::Lg, UiTone::Default),
            text(
                "Delegate reasoning turns to CLI harnesses running on any ACP proxy host (tunnel, VPS, Podman, or on-demand sandbox) while keeping durable state and MCP tools in Nacho.",
                TextSize::Sm,
                UiTone::Muted,
            ),
        ],
    );
    let check = Btn::ui("acp-check-health", "Check health", "check_health")
        .icon("refresh-cw")
        .build();
    justify_row(12, Justify::Between, vec![title_col, check])
}

fn idle_and_mcp_card(snapshot: &ListAcpRemoteRes) -> UiNode {
    let buttons: Vec<UiNode> = IDLE_STEPS
        .iter()
        .map(|(secs, label)| {
            let variant = if snapshot.idle_timeout_secs == *secs {
                ButtonVariant::Primary
            } else {
                ButtonVariant::Ghost
            };
            Btn::ui(
                format!("acp-idle-{secs}"),
                format!("Idle {label}"),
                "set_idle_timeout",
            )
            .icon("clock")
            .variant(variant)
            .payload(json!({ "idle_timeout_secs": secs }))
            .build()
        })
        .collect();
    let mcp_field = "acp-field-mcp-base".to_owned();
    let mcp_row = UiNode::Row {
        gap: 8,
        children: vec![
            text("MCP Callback URL", TextSize::Xs, UiTone::Muted),
            UiNode::TextInput {
                field_id: mcp_field.clone(),
                placeholder: "Auto-synced from remote runtime or enter base URL".to_owned(),
                value: snapshot.mcp_public_base_url.clone().unwrap_or_default(),
                icon: Some("link".to_owned()),
                shortcut_hint: None,
                masked: false,
                service: UI_SERVICE.to_owned(),
                plugin_id: ID.to_owned(),
                submit_action: Some("set_mcp_base_url".to_owned()),
            },
            Btn::ui("acp-save-mcp-base", "Save", "set_mcp_base_url")
                .icon("check")
                .fields(vec![mcp_field])
                .build(),
        ],
    };
    boxed(
        card_style(),
        vec![
            bold("Session Lifecycle & MCP Callback", TextSize::Sm, UiTone::Default),
            UiNode::Row {
                gap: 6,
                children: buttons,
            },
            mcp_row,
        ],
    )
}

fn harnesses_card(snapshot: &ListAcpRemoteRes) -> UiNode {
    let mut rows = vec![
        bold("CLI Harnesses", TextSize::Sm, UiTone::Default),
        text(
            "Enabled harnesses appear under ACP Remote Agents in the model picker. Disable built-in CLI tools to route all file and build actions through Nacho MCP.",
            TextSize::Xs,
            UiTone::Muted,
        ),
    ];
    for harness in &snapshot.harnesses {
        rows.push(harness_row(harness));
    }
    boxed(card_style(), rows)
}

fn harness_row(harness: &AcpHarnessProfile) -> UiNode {
    let left = boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            bold(&harness.label, TextSize::Sm, UiTone::Default),
            text(
                format!("cmd: {} {}", harness.command, harness.args.join(" ")),
                TextSize::Xs,
                UiTone::Muted,
            ),
        ],
    );
    let mcp_only = UiNode::ToggleSwitch {
        id: format!("acp-mcp-only-{}", harness.id),
        label: Some("MCP-only".to_owned()),
        checked: harness.disable_default_tools,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "toggle_mcp_only".to_owned(),
        payload: json!({
            "harness_id": harness.id,
            "disable_default_tools": !harness.disable_default_tools,
        }),
    };
    let enabled = UiNode::ToggleSwitch {
        id: format!("acp-enable-{}", harness.id),
        label: Some("Enabled".to_owned()),
        checked: harness.enabled,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "toggle_harness".to_owned(),
        payload: json!({
            "harness_id": harness.id,
            "enabled": !harness.enabled,
        }),
    };
    justify_row(
        8,
        Justify::Between,
        vec![
            left,
            UiNode::Row {
                gap: 8,
                children: if harness.launch.agent_only.is_some() {
                    vec![enabled]
                } else {
                    vec![mcp_only, enabled]
                },
            },
        ],
    )
}

fn host_card(host: &AcpHostDescriptor, active_host_id: &str) -> UiNode {
    let active = host.id == active_host_id;
    let mut rows = vec![host_header(host, active)];
    if let Some(detail) = &host.status_detail {
        rows.push(text(detail.clone(), TextSize::Xs, UiTone::Muted));
    }
    for field in &host.config_fields {
        rows.push(config_field_row(host, field));
    }
    if !host.actions.is_empty() {
        let buttons: Vec<UiNode> = host
            .actions
            .iter()
            .map(|act| host_action_btn(host, act))
            .collect();
        rows.push(UiNode::Row {
            gap: 8,
            children: buttons,
        });
    }
    boxed(card_style(), rows)
}

fn host_header(host: &AcpHostDescriptor, active: bool) -> UiNode {
    let (status_label, status_tone) = match host.readiness {
        AcpHostReadiness::Ready => ("Ready", UiTone::Success),
        AcpHostReadiness::NeedsSetup => ("Needs setup", UiTone::Muted),
        AcpHostReadiness::Error => ("Error", UiTone::Danger),
    };
    let mut badges = vec![
        bold(&host.label, TextSize::Base, UiTone::Default),
        UiNode::Badge {
            label: status_label.to_owned(),
            tone: status_tone,
        },
    ];
    if active {
        badges.push(UiNode::Badge {
            label: "Active".to_owned(),
            tone: UiTone::Accent,
        });
    }
    let left = boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(3),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            UiNode::Row {
                gap: 8,
                children: badges,
            },
            text(&host.description, TextSize::Xs, UiTone::Muted),
        ],
    );
    let pick = Btn::ui(
        format!("acp-select-host-{}", host.id),
        if active { "Selected" } else { "Use host" },
        "select_host",
    )
    .icon("check")
    .variant(if active {
        ButtonVariant::Primary
    } else {
        ButtonVariant::Secondary
    })
    .payload(json!({ "host_id": host.id }))
    .build();
    justify_row(10, Justify::Between, vec![left, pick])
}

fn config_field_row(host: &AcpHostDescriptor, field: &AcpConfigField) -> UiNode {
    let field_id = format!("acp-field-{}-{}", host.id, field.key);
    let input = UiNode::TextInput {
        field_id: field_id.clone(),
        placeholder: field.placeholder.clone(),
        value: field.current_value.clone().unwrap_or_default(),
        icon: Some(if field.secret { "key" } else { "sliders" }.to_owned()),
        shortcut_hint: None,
        masked: field.secret,
        service: host.service.clone(),
        plugin_id: host.plugin_id.clone(),
        submit_action: Some(field.action.clone()),
    };
    let save = Btn::ui(
        format!("acp-save-{}-{}", host.id, field.key),
        "Save",
        &field.action,
    )
    .target(&host.service, &host.plugin_id)
    .icon("check")
    .payload(json!({ "field": field.key }))
    .fields(vec![field_id])
    .build();
    UiNode::Row {
        gap: 8,
        children: vec![text(&field.label, TextSize::Xs, UiTone::Muted), input, save],
    }
}

fn host_action_btn(host: &AcpHostDescriptor, act: &AcpActionButton) -> UiNode {
    Btn::ui(
        format!("acp-act-{}-{}", host.id, act.id),
        &act.label,
        &act.action,
    )
    .target(&host.service, &host.plugin_id)
    .icon(act.icon.as_deref().unwrap_or("sliders"))
    .payload(act.payload.clone().unwrap_or(Value::Null))
    .build()
}

fn card_style() -> NodeStyle {
    NodeStyle {
        axis: Axis::Vertical,
        gap: Some(10),
        padding_x: Some(16),
        padding_y: Some(14),
        bg: Some(SurfaceBg::Card),
        border: Some(BorderSide::All),
        radius: Some(10),
        ..NodeStyle::default()
    }
}

fn boxed(style: NodeStyle, children: Vec<UiNode>) -> UiNode {
    UiNode::Box { style, children }
}

fn justify_row(gap: u16, justify: Justify, children: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(gap),
            align: Some(Align::Center),
            justify: Some(justify),
            ..NodeStyle::default()
        },
        children,
    )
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
