use nacho_contracts::marketplace::{InstalledListRes, InstalledRecord};
use nacho_contracts::services;
use nacho_contracts::ui::{
    Align, Axis, ButtonVariant, DiffLine, DiffLineKind, Justify, NodeStyle, TextSize, UiNode,
    UiSlot, UiSurface, UiTone,
};
use nacho_contracts::workspace::{SnapshotReq, SnapshotRes};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::PRIORITY;
use crate::host::{Host, HostError, call_json, encode};
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action, ListEntry};
use crate::state::{self, StudioState};

pub(crate) const SURFACE_ID: &str = "nacho.ui.workbench.right-drawer";

#[derive(Debug, Deserialize)]
struct KernelStatus {
    #[serde(default)]
    plugins: Vec<PluginRow>,
}

#[derive(Debug, Deserialize)]
struct PluginRow {
    id: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    provides: Vec<String>,
    #[serde(default)]
    state: Value,
}

pub(crate) async fn render<H: Host>(host: &H) -> Result<Value, HostError> {
    let studio = state::load(host).await?;
    let body = body(host, &studio).await?;
    encode(&UiSurface {
        id: SURFACE_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        slot: UiSlot::Named {
            name: "right_drawer".to_owned(),
        },
        priority: PRIORITY,
        root: nodes::frame(vec![header(&studio), body]),
    })
}

fn header(studio: &StudioState) -> UiNode {
    let left = nodes::row(
        4,
        vec![
            nodes::switcher(
                toggle_variant(studio, "plugins"),
                "drawer-plugins",
                "Plugins",
                "plugins",
            ),
            nodes::switcher(
                toggle_variant(studio, "files"),
                "drawer-files",
                "Files",
                "files",
            ),
            nodes::switcher(
                toggle_variant(studio, "marketplace"),
                "drawer-marketplace",
                "Marketplace",
                "marketplace",
            ),
        ],
    );
    let close = Action::new("drawer-close", "service.ui.shell", "close_drawer")
        .icon("x")
        .variant(ButtonVariant::Icon)
        .build();
    nodes::boxed(nodes::header_style(), vec![left, close])
}

fn toggle_variant(studio: &StudioState, name: &str) -> ButtonVariant {
    if studio.drawer_is(name) {
        ButtonVariant::Secondary
    } else {
        ButtonVariant::Ghost
    }
}

async fn body<H: Host>(host: &H, studio: &StudioState) -> Result<UiNode, HostError> {
    let children = if studio.drawer_is("plugins") {
        plugins_panel(host).await
    } else if studio.drawer_is("files") {
        files_panel(host, studio).await?
    } else if studio.drawer_is("marketplace") {
        marketplace_panel(host).await
    } else {
        vec![hint("Open plugins, files, or marketplace.")]
    };
    Ok(UiNode::Scroll {
        id: "drawer-scroll".to_owned(),
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            padding_x: Some(12),
            padding_y: Some(12),
            gap: Some(6),
            ..NodeStyle::default()
        },
        children,
    })
}

async fn plugins_panel<H: Host>(host: &H) -> Vec<UiNode> {
    let rows = kernel_plugins(host).await;
    let mut children = vec![summary(&rows)];
    children.extend(rows.iter().map(plugin_row));
    children
}

async fn kernel_plugins<H: Host>(host: &H) -> Vec<PluginRow> {
    let Ok(value) = host
        .call(services::KERNEL_CONTROL, "status", Value::Null)
        .await
    else {
        return Vec::new();
    };
    serde_json::from_value::<KernelStatus>(value)
        .map(|status| status.plugins)
        .unwrap_or_default()
}

fn summary(rows: &[PluginRow]) -> UiNode {
    let active = rows.iter().filter(|row| active(row)).count();
    nodes::mono(
        format!("{} plugins · {active} active", rows.len()),
        TextSize::Xs,
        UiTone::Muted,
    )
}

fn active(row: &PluginRow) -> bool {
    row.state.as_str() == Some("Active")
}

fn plugin_row(row: &PluginRow) -> UiNode {
    let tone = if active(row) {
        UiTone::Success
    } else {
        UiTone::Muted
    };
    let detail = format!("v{} · {}", row.version, row.provides.join(" · "));
    let info = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            gap: Some(2),
            ..NodeStyle::default()
        },
        vec![
            nodes::text(&row.id, TextSize::Sm, UiTone::Default),
            nodes::text(detail, TextSize::Xs, UiTone::Muted),
        ],
    );
    let toggle = UiNode::ToggleSwitch {
        id: format!("plugin-{}", row.id),
        label: None,
        checked: active(row),
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "toggle_plugin".to_owned(),
        payload: json!({ "plugin_id": &row.id }),
    };
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(8),
            ..NodeStyle::default()
        },
        vec![nodes::status_dot(tone), info, toggle],
    )
}

async fn files_panel<H: Host>(host: &H, studio: &StudioState) -> Result<Vec<UiNode>, HostError> {
    let Some(session_id) = studio.selected_session_id.clone() else {
        return Ok(vec![hint("Select a session to browse files.")]);
    };
    let request = SnapshotReq { session_id };
    let snapshot: SnapshotRes = call_json(host, services::WORKSPACE, "snapshot", &request).await?;
    let mut children = vec![nodes::mono(
        format!("{} files", snapshot.files.len()),
        TextSize::Xs,
        UiTone::Muted,
    )];
    for (path, content) in &snapshot.files {
        children.push(file_item(studio, path, content.len()));
    }
    if snapshot.files.is_empty() {
        children.push(hint("No files yet."));
    }
    if let Some(path) = &studio.selected_file
        && let Some(content) = snapshot.files.get(path)
    {
        children.extend(diff_nodes(path, content));
    }
    Ok(children)
}

fn file_item(studio: &StudioState, path: &str, len: usize) -> UiNode {
    let selected = studio.selected_file.as_deref() == Some(path);
    ListEntry::new(&format!("file-{path}"), path)
        .icon("file-code")
        .trailing(Some(&format!("{len}B")))
        .active(selected)
        .action(SERVICE, "select_file")
        .payload(json!({ "path": path }))
        .build()
}

fn diff_nodes(path: &str, content: &str) -> Vec<UiNode> {
    let lines: Vec<DiffLine> = content
        .lines()
        .enumerate()
        .map(|(index, text)| DiffLine {
            kind: DiffLineKind::Context,
            line_no: Some(index as u32 + 1),
            text: text.to_owned(),
        })
        .collect();
    let additions = lines.len() as u32;
    vec![
        nodes::row(
            6,
            vec![
                nodes::badge(format!("+{additions}"), UiTone::Success),
                nodes::mono(path, TextSize::Xs, UiTone::Muted),
            ],
        ),
        UiNode::DiffView {
            path: path.to_owned(),
            additions,
            deletions: 0,
            lines,
        },
    ]
}

async fn marketplace_panel<H: Host>(host: &H) -> Vec<UiNode> {
    let version = marketplace_version(host).await;
    let installed = installed_plugins(host).await;
    let mut children = vec![marketplace_header(&version)];
    if installed.is_empty() {
        children.push(hint("No plugins installed."));
    }
    children.extend(installed.iter().map(record_row));
    children
}

fn marketplace_header(version: &str) -> UiNode {
    let badge = nodes::badge(format!("v{version}"), UiTone::Accent);
    let title = nodes::text("Marketplace", TextSize::Sm, UiTone::Default);
    let refresh = Action::new("market-refresh", SERVICE, "refresh_marketplace")
        .icon("refresh-cw")
        .label("Refresh")
        .variant(ButtonVariant::Ghost)
        .build();
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            ..NodeStyle::default()
        },
        vec![nodes::row(6, vec![badge, title]), refresh],
    )
}

async fn marketplace_version<H: Host>(host: &H) -> String {
    host.call(services::MARKETPLACE, "version", Value::Null)
        .await
        .ok()
        .and_then(|value| {
            value
                .get("version")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "unknown".to_owned())
}

async fn installed_plugins<H: Host>(host: &H) -> Vec<InstalledRecord> {
    host.call(services::MARKETPLACE, "list_installed", Value::Null)
        .await
        .ok()
        .and_then(|value| serde_json::from_value::<InstalledListRes>(value).ok())
        .map(|response| response.installed)
        .unwrap_or_default()
}

fn record_row(record: &InstalledRecord) -> UiNode {
    ListEntry::new(&format!("market-{}", record.id), &record.id)
        .icon("store")
        .subtitle(Some(&record.version))
        .trailing(Some("installed"))
        .build()
}

fn hint(message: &str) -> UiNode {
    nodes::text(message, TextSize::Sm, UiTone::Muted)
}
