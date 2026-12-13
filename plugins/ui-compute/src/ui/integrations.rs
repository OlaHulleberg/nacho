use nacho_contracts::acp_remote::{
    AcpHarnessIntegrations, AcpHarnessProfile, AcpIntegrationConnection, AcpIntegrationInfo,
    AcpIntegrationMethodKind,
};
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, DropdownItem, DropdownTriggerStyle, Justify,
    MenuDivider, MenuPlacement, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde_json::json;

use crate::manifest::{ID, UI_SERVICE};
use crate::model::ComputeView;
use crate::state::ComputeUiState;
use crate::ui::primitives::{Btn, bold, boxed, hrow, text, vcol};

pub(crate) fn multi_provider_subtitle(
    view: &ComputeView,
    ui_state: &ComputeUiState,
    harness: &AcpHarnessProfile,
    host_label: &str,
) -> (UiTone, String) {
    if ui_state.installing_harness.as_deref() == Some(harness.id.as_str()) {
        return (
            UiTone::Warning,
            format!("Installing... · runs on {host_label}"),
        );
    }
    let Some(entry) = view.integrations_for(&harness.id) else {
        return (
            UiTone::Muted,
            format!("Not installed · runs on {host_label}"),
        );
    };
    if !entry.installed {
        return (
            UiTone::Muted,
            format!("Not installed · runs on {host_label}"),
        );
    }
    let connected: Vec<&str> = entry
        .integrations
        .iter()
        .filter(|item| !item.connections.is_empty())
        .map(|item| item.name.as_str())
        .collect();
    match connected.len() {
        0 => (
            UiTone::Muted,
            format!("Installed · add a provider · runs on {host_label}"),
        ),
        1 => (
            UiTone::Success,
            format!("{} · runs on {host_label}", connected[0]),
        ),
        n => (
            UiTone::Success,
            format!("{n} providers · runs on {host_label}"),
        ),
    }
}

pub(crate) fn multi_provider_trailing(
    view: &ComputeView,
    ui_state: &ComputeUiState,
    harness: &AcpHarnessProfile,
    host_ready: bool,
) -> Option<UiNode> {
    if ui_state.installing_harness.as_deref() == Some(harness.id.as_str()) {
        return Some(UiNode::Spinner {
            label: Some("Installing...".to_owned()),
            size: Some(14),
        });
    }
    let entry = view.integrations_for(&harness.id);
    let installed = entry.is_some_and(|e| e.installed);
    if !installed {
        return Some(install_btn(harness, host_ready, ButtonVariant::Secondary));
    }
    let connected_any = entry.is_some_and(|e| {
        e.integrations
            .iter()
            .any(|item| !item.connections.is_empty())
    });
    if connected_any {
        return None;
    }
    Some(
        Btn::ui(format!("compute-add-prov-row-{}", harness.id), "toggle_expand_agent")
            .label("Add provider")
            .icon("plus")
            .variant(ButtonVariant::Secondary)
            .payload(json!({ "id": harness.id }))
            .build(),
    )
}

pub(crate) fn multi_provider_section(
    view: &ComputeView,
    ui_state: &ComputeUiState,
    harness: &AcpHarnessProfile,
    host_label: &str,
) -> Vec<UiNode> {
    let host_ready = view.active_host_ready();
    if ui_state.installing_harness.as_deref() == Some(harness.id.as_str()) {
        return vec![UiNode::Spinner {
            label: Some(format!("Installing {} on {host_label}...", harness.label)),
            size: Some(15),
        }];
    }
    if ui_state.loading_integrations.as_deref() == Some(harness.id.as_str()) {
        return vec![UiNode::Spinner {
            label: Some(format!("Loading {} providers...", harness.label)),
            size: Some(15),
        }];
    }
    let Some(entry) = view.integrations_for(&harness.id).filter(|e| e.installed) else {
        return vec![not_installed_row(harness, host_label, host_ready)];
    };
    installed_providers_nodes(harness, entry)
}

fn install_btn(
    harness: &AcpHarnessProfile,
    host_ready: bool,
    variant: ButtonVariant,
) -> UiNode {
    let mut btn = Btn::ui(format!("compute-install-{}", harness.id), "install_harness")
        .label("Install")
        .icon("download")
        .variant(variant)
        .disabled(!host_ready)
        .payload(json!({ "harness_id": harness.id }));
    if !host_ready {
        btn = btn.tooltip("Connect an agent host below first");
    }
    btn.build()
}

fn not_installed_row(harness: &AcpHarnessProfile, host_label: &str, host_ready: bool) -> UiNode {
    hrow(
        12,
        Justify::Between,
        vec![
            vcol(
                2,
                vec![
                    bold("Runtime", TextSize::Xs, UiTone::Muted),
                    text(
                        if host_ready {
                            format!("Not installed on {host_label}")
                        } else {
                            format!("Connect {host_label} first")
                        },
                        TextSize::Xs,
                        UiTone::Default,
                    ),
                ],
            ),
            install_btn(harness, host_ready, ButtonVariant::Primary),
        ],
    )
}

fn installed_providers_nodes(
    harness: &AcpHarnessProfile,
    entry: &AcpHarnessIntegrations,
) -> Vec<UiNode> {
    let connected: Vec<&AcpIntegrationInfo> = entry
        .integrations
        .iter()
        .filter(|item| !item.connections.is_empty())
        .collect();
    let mut nodes = vec![providers_header_bar(harness, entry, connected.len())];
    if connected.is_empty() {
        nodes.push(text(
            "No providers connected yet. Pick a provider from Add provider to sign in or paste an API key.",
            TextSize::Xs,
            UiTone::Muted,
        ));
    } else {
        let rows: Vec<UiNode> = connected
            .into_iter()
            .flat_map(|item| {
                item.connections
                    .iter()
                    .map(|conn| connected_provider_row(&harness.id, item, conn))
                    .collect::<Vec<_>>()
            })
            .collect();
        nodes.push(provider_card_group(rows));
    }
    nodes
}

fn providers_header_bar(
    harness: &AcpHarnessProfile,
    entry: &AcpHarnessIntegrations,
    connected_count: usize,
) -> UiNode {
    let subtitle = match connected_count {
        0 => format!("{} available", entry.integrations.len()),
        1 => format!("1 connected · {} available", entry.integrations.len()),
        n => format!("{n} connected · {} available", entry.integrations.len()),
    };
    let dropdown = add_provider_dropdown(harness, &entry.integrations);
    let refresh = Btn::ui(
        format!("compute-refresh-int-{}", harness.id),
        "refresh_integrations",
    )
    .icon("refresh-cw")
    .variant(ButtonVariant::Ghost)
    .tooltip("Refresh providers and models")
    .payload(json!({ "harness_id": harness.id }))
    .build();
    hrow(
        10,
        Justify::Between,
        vec![
            vcol(
                2,
                vec![
                    bold("Providers", TextSize::Xs, UiTone::Muted),
                    text(&subtitle, TextSize::Xs, UiTone::Muted),
                ],
            ),
            hrow(6, Justify::End, vec![dropdown, refresh]),
        ],
    )
}

fn add_provider_dropdown(
    harness: &AcpHarnessProfile,
    integrations: &[AcpIntegrationInfo],
) -> UiNode {
    let items: Vec<DropdownItem> = integrations
        .iter()
        .map(|item| integration_dropdown_item(&harness.id, item))
        .collect();
    UiNode::Dropdown {
        search_placeholder: None,
        id: format!("compute-add-provider-dd-{}", harness.id),
        label: "Add provider".to_owned(),
        subtitle: None,
        icon: Some("plus".to_owned()),
        avatar: None,
        status_tone: None,
        variant: ButtonVariant::Secondary,
        trigger_style: DropdownTriggerStyle::Default,
        placement: MenuPlacement::default(),
        menu_animation: None,
        items,
        side_panel: None,
        header_action: None,
        rail_actions: Vec::new(),
        on_open_action: None,
    }
}

fn integration_dropdown_item(harness_id: &str, item: &AcpIntegrationInfo) -> DropdownItem {
    let has_oauth = item
        .methods
        .iter()
        .any(|m| m.kind == AcpIntegrationMethodKind::OAuth);
    let has_key = item
        .methods
        .iter()
        .any(|m| m.kind == AcpIntegrationMethodKind::Key);
    let subtitle = match (has_oauth, has_key) {
        (true, true) => Some("Sign in · API key".to_owned()),
        (true, false) => Some("Sign in".to_owned()),
        (false, true) => Some("API key".to_owned()),
        (false, false) => None,
    };
    let connected = !item.connections.is_empty();
    DropdownItem {
        id: format!("int-{harness_id}-{}", item.id),
        label: item.name.clone(),
        subtitle,
        icon: Some(if connected { "check" } else { "plug" }.to_owned()),
        badge: connected.then(|| "Connected".to_owned()),
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        detail: None,
        divider: MenuDivider::None,
        active: connected,
        disabled: false,
        tone: if connected {
            UiTone::Success
        } else {
            UiTone::Default
        },
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "open_integration_connect".to_owned(),
        payload: json!({
            "harness_id": harness_id,
            "integration_id": item.id,
        }),
        pin: None,
    }
}

fn connected_provider_row(
    harness_id: &str,
    item: &AcpIntegrationInfo,
    conn: &AcpIntegrationConnection,
) -> UiNode {
    let subtitle = connection_subtitle(item, conn);
    let left = hrow(
        10,
        Justify::Start,
        vec![
            UiNode::StatusDot {
                tone: UiTone::Success,
                size: Some(6),
            },
            vcol(
                1,
                vec![
                    bold(&item.name, TextSize::Xs, UiTone::Default),
                    text(&subtitle, TextSize::Xs, UiTone::Muted),
                ],
            ),
        ],
    );
    let actions = disconnect_action_vec(harness_id, conn);
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(10),
            padding_x: Some(12),
            padding_y: Some(9),
            ..NodeStyle::default()
        },
        vec![left, hrow(6, Justify::End, actions)],
    )
}

fn connection_subtitle(item: &AcpIntegrationInfo, conn: &AcpIntegrationConnection) -> String {
    let method_text = match conn.method.as_deref() {
        Some("oauth") => "OAuth",
        Some("key") => "API key",
        Some("env") => "Environment",
        Some(other) => other,
        None => "Connected",
    };
    if conn.label.eq_ignore_ascii_case(&item.name) {
        method_text.to_owned()
    } else {
        format!("{} · {method_text}", conn.label)
    }
}

fn disconnect_action_vec(harness_id: &str, conn: &AcpIntegrationConnection) -> Vec<UiNode> {
    if !conn.removable {
        return Vec::new();
    }
    vec![
        Btn::ui(
            format!("compute-int-disc-{harness_id}-{}", conn.id),
            "disconnect_integration",
        )
        .label("Disconnect")
        .variant(ButtonVariant::Ghost)
        .payload(json!({
            "harness_id": harness_id,
            "credential_id": conn.id,
        }))
        .build(),
    ]
}

fn provider_card_group(rows: Vec<UiNode>) -> UiNode {
    let mut items = Vec::new();
    for (idx, row) in rows.into_iter().enumerate() {
        if idx > 0 {
            items.push(UiNode::Divider);
        }
        items.push(row);
    }
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            radius: Some(10),
            ..NodeStyle::default()
        },
        items,
    )
}
