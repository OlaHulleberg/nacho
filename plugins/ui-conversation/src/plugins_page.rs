use nacho_contracts::services;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde::Deserialize;
use serde_json::json;

use crate::host::Host;
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action};

#[derive(Debug, Clone, Default, Deserialize)]
struct KernelStatus {
    #[serde(default)]
    plugins: Vec<PluginRow>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct PluginRow {
    id: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    provides: Vec<String>,
    #[serde(default)]
    state: serde_json::Value,
}

pub(crate) async fn page<H: Host>(host: &H) -> UiNode {
    let status = status(host).await;
    let extensions: Vec<&PluginRow> = status.plugins.iter().filter(|row| !core(row)).collect();
    let core: Vec<&PluginRow> = status.plugins.iter().filter(|row| core(row)).collect();
    let active = status.plugins.iter().filter(|row| is_active(row)).count();
    let mut children = vec![header(active, &status)];
    children.push(extensions_section(&extensions));
    children.push(UiNode::Collapsible {
        id: "plugins-core-group".to_owned(),
        title: "Core Host & Kernel".to_owned(),
        subtitle: Some("Protected system capabilities".to_owned()),
        trailing: Some(format!("{}", core.len())),
        icon: Some("shield".to_owned()),
        tone: UiTone::Muted,
        default_open: false,
        children: vec![core_section(&core)],
    });
    let inner = nodes::centered(820, 20, children);
    UiNode::Scroll {
        id: "plugins-scroll".to_owned(),
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            padding_x: Some(28),
            padding_y: Some(28),
            animation: Some(nodes::fade_in()),
            ..NodeStyle::default()
        },
        children: vec![inner],
    }
}

async fn status<H: Host>(host: &H) -> KernelStatus {
    host.call(services::KERNEL_CONTROL, "status", serde_json::Value::Null)
        .await
        .ok()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

fn core(row: &PluginRow) -> bool {
    row.id.starts_with("nacho.host.")
        || row.id == "nacho.ui-registry"
        || row.id == "nacho.ui.shell"
}

fn is_active(row: &PluginRow) -> bool {
    row.state.as_str() == Some("Active")
}

fn is_failed(row: &PluginRow) -> bool {
    row.state.get("Failed").is_some()
}

fn header(active: usize, status: &KernelStatus) -> UiNode {
    let mut badges = vec![
        nodes::bold("Plugins", TextSize::Xl, UiTone::Default),
        nodes::badge(format!("{active} active"), UiTone::Success),
    ];
    if active != status.plugins.len() {
        badges.push(nodes::badge(
            format!("{} total", status.plugins.len()),
            UiTone::Muted,
        ));
    }
    let title = nodes::row(10, badges);
    let browse = Action::new("plugins-browse", "service.ui.shell", "set_view")
        .icon("store")
        .label("Browse Marketplace")
        .variant(ButtonVariant::Secondary)
        .payload(json!({ "view": "marketplace" }))
        .build();
    nodes::justify_row(10, Justify::Between, vec![title, browse])
}

fn extensions_section(rows: &[&PluginRow]) -> UiNode {
    let subtitle = nodes::text(
        "Extensions, providers, runtimes & Studio UI",
        TextSize::Xs,
        UiTone::Muted,
    );
    let mut children = vec![section_title("Studio Extensions", subtitle)];
    if rows.is_empty() {
        children.push(nodes::text(
            "No extensions installed yet.",
            TextSize::Sm,
            UiTone::Muted,
        ));
    } else {
        children.push(UiNode::Grid {
            columns: 2,
            gap: 12,
            children: rows.iter().map(|row| extension_card(row)).collect(),
        });
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(10),
            ..NodeStyle::default()
        },
        children,
    )
}

fn section_title(title: &str, subtitle: UiNode) -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            ..NodeStyle::default()
        },
        vec![
            nodes::bold(title, TextSize::Sm, UiTone::Default),
            subtitle,
        ],
    )
}

fn extension_card(row: &PluginRow) -> UiNode {
    let info = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(3),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            nodes::row(
                6,
                vec![
                    UiNode::StatusDot {
                        tone: tone(row),
                        size: None,
                    },
                    nodes::bold(row.id.as_str(), TextSize::Sm, UiTone::Default),
                    nodes::text(format!("v{}", row.version), TextSize::Xs, UiTone::Muted),
                ],
            ),
            nodes::text(provides_label(row), TextSize::Xs, UiTone::Muted),
        ],
    );
    let toggle = UiNode::ToggleSwitch {
        id: format!("plugin-{}", row.id),
        label: None,
        checked: is_active(row),
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "unload_plugin".to_owned(),
        payload: json!({ "plugin_id": &row.id }),
    };
    let card = NodeStyle {
        axis: Axis::Horizontal,
        align: Some(Align::Center),
        gap: Some(10),
        padding_x: Some(14),
        padding_y: Some(12),
        radius: Some(12),
        bg: Some(SurfaceBg::Card),
        border: Some(BorderSide::All),
        ..NodeStyle::default()
    };
    nodes::boxed(card, vec![info, toggle])
}

fn provides_label(row: &PluginRow) -> String {
    if row.provides.is_empty() {
        "no services".to_owned()
    } else {
        row.provides.join(" · ")
    }
}

fn tone(row: &PluginRow) -> UiTone {
    if is_failed(row) {
        UiTone::Danger
    } else if is_active(row) {
        UiTone::Success
    } else {
        UiTone::Muted
    }
}

fn core_section(rows: &[&PluginRow]) -> UiNode {
    let subtitle = nodes::text(
        "Core host & kernel capabilities are always protected",
        TextSize::Xs,
        UiTone::Muted,
    );
    let mut children = vec![section_title("Core Host & Kernel", subtitle)];
    children.extend(rows.iter().map(|row| core_row(row)));
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(6),
            ..NodeStyle::default()
        },
        children,
    )
}

fn core_row(row: &PluginRow) -> UiNode {
    let info = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(2),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            nodes::text(row.id.as_str(), TextSize::Xs, UiTone::Default),
            nodes::text(provides_label(row), TextSize::Xs, UiTone::Muted),
        ],
    );
    let style = NodeStyle {
        axis: Axis::Horizontal,
        align: Some(Align::Center),
        gap: Some(10),
        padding_x: Some(12),
        padding_y: Some(8),
        radius: Some(10),
        bg: Some(SurfaceBg::Panel),
        border: Some(BorderSide::All),
        ..NodeStyle::default()
    };
    nodes::boxed(
        style,
        vec![
            UiNode::StatusDot {
                tone: tone(row),
                size: None,
            },
            info,
            nodes::badge("Core", UiTone::Muted),
        ],
    )
}