mod policy;
mod repositories;

use nacho_contracts::github::{
    GithubAuthMode, GithubCloudAccountView, GithubCloudDeviceFlowView, GithubCloudWritePolicy,
};
use nacho_contracts::services;
use nacho_contracts::ui::{
    Align, Axis, ButtonVariant, FontFamily, FontWeightSpec, NodeStyle, SurfaceBg, TextSize, UiNode,
    UiSurface, UiTone,
};
use serde_json::{Value, json};

use crate::client;
use crate::cloud;
use crate::host::{Host, HostError, call_json, call_void, encode};
use crate::manifest::ID;
use crate::write;

const UI_SHELL: &str = "service.ui.shell";
const SETTINGS_ID: &str = "github";
const SETTINGS_SLOT: &str = "settings:github";
const SETTINGS_SURFACE: &str = "nacho.github.settings";

pub(crate) async fn register<H: Host>(host: &H) {
    let section = json!({
        "id": SETTINGS_ID,
        "plugin_id": ID,
        "label": "GitHub",
        "icon": "github",
        "slot": SETTINGS_SLOT,
        "parent": "integrations",
        "order": 10
    });
    let _ = call_void(host, UI_SHELL, "register_settings_section", &section).await;
    let provider = json!({
        "id": "nacho.github.settings",
        "plugin_id": ID,
        "service": services::GITHUB,
        "slot": SETTINGS_SLOT,
        "priority": 100,
        "scoped_invalidation": true
    });
    let _ = call_void(host, UI_SHELL, "register_slot_provider", &provider).await;
}

pub(crate) async fn unregister<H: Host>(host: &H) {
    let _ = call_void(
        host,
        UI_SHELL,
        "unregister_plugin",
        &json!({ "plugin_id": ID }),
    )
    .await;
}

pub(crate) async fn render<H: Host>(host: &H, input: Value) -> Result<Value, HostError> {
    let slot = input
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or(SETTINGS_SLOT);
    match slot {
        SETTINGS_SLOT => encode(&surface(SETTINGS_SURFACE, settings_page(host).await)),
        _ => Ok(Value::Null),
    }
}

fn surface(id: &str, root: UiNode) -> UiSurface {
    UiSurface {
        id: id.to_owned(),
        plugin_id: ID.to_owned(),
        service: services::GITHUB.to_owned(),
        priority: 100,
        root,
    }
}

async fn settings_page<H: Host>(host: &H) -> UiNode {
    let mut sections = vec![heading()];
    match crate::api::cloud_settings_view(host).await {
        Ok(mut view) => {
            if view.connected
                && view.warning.is_none()
                && let Ok(cfg) = cloud::config_from_view(&view)
                && let Ok(Some(issue)) = write::load_credential_issue(host).await
                && issue.config_marker == client::config_marker(&cfg)
            {
                view.warning = Some(issue.message);
            }
            let gh_cli_ready = !host.cloud()
                && !view.connected
                && view.device_flow.is_none()
                && client::gh_cli_ready(host).await;
            sections.push(policy::account(
                &view,
                pending_count(host).await,
                !host.cloud(),
                gh_cli_ready,
            ));
            if view.connected || !view.repo_policies.is_empty() {
                sections.push(repositories::group(&view));
            }
        }
        Err(_) => sections.push(policy::unavailable()),
    }
    column(16, sections)
}

async fn pending_count<H: Host>(host: &H) -> usize {
    use nacho_contracts::decision::{DecisionStatus, ListDecisionsReq, ListDecisionsRes};
    let result: Result<ListDecisionsRes, _> = call_json(
        host,
        services::DECISIONS,
        "list",
        &ListDecisionsReq::default(),
    )
    .await;
    match result {
        Ok(list) => list
            .decisions
            .iter()
            .filter(|item| {
                item.request.plugin_id.as_deref() == Some(ID)
                    && item.status == DecisionStatus::Pending
            })
            .count(),
        Err(_) => write::pending_requests(host)
            .await
            .map_or(0, |items| items.len()),
    }
}

fn heading() -> UiNode {
    boxed(
        NodeStyle {
            font_family: Some(FontFamily::Serif),
            ..Default::default()
        },
        vec![UiNode::RichText {
            value: "GitHub".to_owned(),
            size: TextSize::Xl,
            tone: UiTone::Default,
            bold: false,
            mono: false,
            truncate: false,
            color: None,
            size_px: Some(28),
            weight: Some(FontWeightSpec::Normal),
        }],
    )
}

fn identity(symbol: &str, title: &str, detail: &str, control: UiNode) -> UiNode {
    inset(vec![line(vec![
        icon(symbol, UiTone::Muted),
        grow(vec![bold(title), text(detail, TextSize::Xs, UiTone::Muted)]),
        control,
    ])])
}

fn section(children: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            radius: Some(10),
            bg: Some(SurfaceBg::Card),
            ..Default::default()
        },
        children,
    )
}

fn inset(children: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            padding_x: Some(16),
            padding_y: Some(12),
            gap: Some(8),
            ..Default::default()
        },
        children,
    )
}

fn line(children: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(12),
            ..Default::default()
        },
        children,
    )
}

fn grow(children: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            flex_grow: Some(1),
            gap: Some(4),
            ..Default::default()
        },
        children,
    )
}

fn icon(name: &str, tone: UiTone) -> UiNode {
    UiNode::Icon {
        name: name.to_owned(),
        tone,
        size: Some(16),
        color: None,
    }
}

fn boxed(style: NodeStyle, children: Vec<UiNode>) -> UiNode {
    UiNode::Box { style, children }
}

fn column(gap: u16, children: Vec<UiNode>) -> UiNode {
    UiNode::Column { gap, children }
}

fn text(value: &str, size: TextSize, tone: UiTone) -> UiNode {
    UiNode::RichText {
        value: value.to_owned(),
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

fn bold(value: &str) -> UiNode {
    UiNode::RichText {
        value: value.to_owned(),
        size: TextSize::Sm,
        tone: UiTone::Default,
        bold: true,
        mono: false,
        truncate: false,
        color: None,
        size_px: None,
        weight: None,
    }
}
