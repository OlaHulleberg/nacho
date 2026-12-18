mod policy;

use nacho_contracts::github::{
    GithubCloudAccountView, GithubCloudWritePolicy, GithubConfig, GithubStatusRes,
};
use nacho_contracts::runtime::{
    IntegrationSettingsReq, IntegrationSettingsRes, ListRuntimesRes, RuntimeReadiness,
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
use crate::store;
use crate::write::{self, WritePolicy};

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
        "order": 35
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
        SETTINGS_SLOT => encode(&surface(SETTINGS_SURFACE, settings_page(host).await?)),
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

async fn settings_page<H: Host>(host: &H) -> Result<UiNode, HostError> {
    if host.cloud() {
        return cloud_settings_page(host).await;
    }
    let cfg = store::load_config(host).await?;
    let status = client::status_from_config(cfg.as_ref());
    let policy = write::load_policy(host).await?;
    let issue = write::load_credential_issue(host).await?.filter(|issue| {
        cfg.as_ref()
            .is_some_and(|cfg| client::config_marker(cfg) == issue.config_marker)
    });
    let pending = write::pending_requests(host).await?.len();
    let connection = connection(
        &status,
        cfg.as_ref(),
        issue.as_ref().map(|i| i.message.as_str()),
    );
    let privacy = line(vec![
        icon("lock", UiTone::Muted),
        text(
            "Credentials stay on this device and are excluded from profile sync. Local pushes use your local Git credentials and helpers.",
            TextSize::Xs,
            UiTone::Muted,
        ),
    ]);
    let cloud_account = match cloud_status_from_runtime(host).await {
        Some(view) => policy::cloud_account(Some(&view), &[], true),
        None => policy::cloud_account(None, &[], true),
    };
    Ok(column(
        16,
        vec![
            heading(),
            connection,
            policy::group(policy, pending),
            cloud_account,
            privacy,
        ],
    ))
}

async fn cloud_settings_page<H: Host>(host: &H) -> Result<UiNode, HostError> {
    let view = cloud::account(host).await.ok();
    let policy = match &view {
        Some(view) => cloud::write_policy(view),
        None => WritePolicy::Ask,
    };
    let pending = write::pending_requests(host).await?.len();
    let cloud_account = policy::cloud_account(view.as_ref(), &[], false);
    let privacy = line(vec![
        icon("lock", UiTone::Muted),
        text(
            "Cloud credentials are stored encrypted at rest by the Cloud deployment and never sync to this device. Cloud Git operations use short-lived scoped capabilities.",
            TextSize::Xs,
            UiTone::Muted,
        ),
    ]);
    Ok(column(
        16,
        vec![
            heading(),
            cloud_account,
            policy::group(policy, pending),
            privacy,
        ],
    ))
}

async fn cloud_status_from_runtime<H: Host>(host: &H) -> Option<GithubCloudAccountView> {
    let runtimes: ListRuntimesRes =
        call_json(host, services::RUNTIMES, "list", &Value::Null).await.ok()?;
    let target = runtimes.runtimes.into_iter().find(|target| {
        target.enabled
            && target.readiness == RuntimeReadiness::Ready
            && target
                .capabilities
                .iter()
                .any(|cap| cap == "integration_settings_v1")
    })?;
    let req = IntegrationSettingsReq {
        integration: "github".to_owned(),
        action: "status".to_owned(),
        payload: json!({}),
    };
    let input = encode(&req).ok()?;
    let value = host.call(&target.service, "integration_settings", input).await.ok()?;
    let res: IntegrationSettingsRes = serde_json::from_value(value).ok()?;
    if !res.ok {
        return None;
    }
    serde_json::from_value(res.data?).ok()
}

fn heading() -> UiNode {
    let title = boxed(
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
    );
    column(
        4,
        vec![
            title,
            text(
                "Manage the account agents use and when they need approval to write.",
                TextSize::Xs,
                UiTone::Muted,
            ),
        ],
    )
}

fn connection(status: &GithubStatusRes, cfg: Option<&GithubConfig>, issue: Option<&str>) -> UiNode {
    let mut rows = Vec::new();
    if let Some(cfg) = cfg {
        let label = format!(
            "Connected as {}",
            status.account.as_deref().unwrap_or("GitHub")
        );
        let detail = format!(
            "{} · {} · Fingerprint {}",
            auth_label(status.auth_mode),
            status.api_base,
            &client::config_marker(cfg)[..8]
        );
        let sign_out = button("github-sign-out", "Sign out", "sign_out", None);
        rows.push(identity("github", &label, &detail, sign_out));
        rows.push(UiNode::Divider);
    }
    let mut form = Vec::new();
    if let Some(message) = issue {
        form.push(line(vec![
            icon("triangle-alert", UiTone::Warning),
            grow(vec![text(message, TextSize::Sm, UiTone::Default)]),
        ]));
    }
    let title = if status.connected {
        "Switch account"
    } else {
        "Connect an account"
    };
    let cli = button(
        "github-sign-in",
        "Import gh CLI login",
        "sign_in",
        Some("terminal"),
    );
    form.push(line(vec![grow(vec![bold(title)]), cli]));
    form.push(token_entry_row(status.connected));
    rows.push(inset(form));
    section(rows)
}

fn identity(symbol: &str, title: &str, detail: &str, control: UiNode) -> UiNode {
    inset(vec![line(vec![
        icon(symbol, UiTone::Muted),
        grow(vec![bold(title), text(detail, TextSize::Xs, UiTone::Muted)]),
        control,
    ])])
}

fn button(id: &str, label: &str, action: &str, icon: Option<&str>) -> UiNode {
    UiNode::ActionButton {
        id: id.to_owned(),
        label: Some(label.to_owned()),
        icon: icon.map(str::to_owned),
        tooltip: None,
        variant: ButtonVariant::Secondary,
        service: services::GITHUB.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: action.to_owned(),
        payload: json!({}),
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    }
}

fn token_entry_row(connected: bool) -> UiNode {
    let token_input = UiNode::TextInput {
        field_id: "github-token".to_owned(),
        placeholder: "Access or installation token".to_owned(),
        value: String::new(),
        icon: Some("key-round".to_owned()),
        shortcut_hint: None,
        masked: true,
        service: services::GITHUB.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("configure_token".to_owned()),
    };
    let save = UiNode::ActionButton {
        id: "github-save-token".to_owned(),
        label: Some("Connect".to_owned()),
        icon: None,
        tooltip: None,
        variant: if connected {
            ButtonVariant::Secondary
        } else {
            ButtonVariant::Primary
        },
        service: services::GITHUB.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "configure_token".to_owned(),
        payload: json!({}),
        field_ids: vec!["github-token".to_owned()],
        disabled: false,
        loading: false,
    };
    line(vec![grow(vec![token_input]), save])
}

fn auth_label(mode: Option<nacho_contracts::github::GithubAuthMode>) -> &'static str {
    match mode {
        Some(nacho_contracts::github::GithubAuthMode::AppInstallation) => "GitHub App",
        Some(nacho_contracts::github::GithubAuthMode::GhCli) => "GitHub CLI",
        Some(nacho_contracts::github::GithubAuthMode::Token) => "Token",
        None => "unknown",
    }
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
