mod catalog;
mod collections;
mod navigation;
mod sources;
pub(crate) use catalog::{browse, icon_tile, name, tile, title, updates};
pub(crate) use navigation::{breadcrumb, search, tab_bar};

use nacho_contracts::services;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, FontWeightSpec, Justify, NodeColors, NodeStyle,
    SurfaceBg, TextSize, UiNode, UiTone,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::host::Host;
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action};
use crate::state::PluginsViewState;

use self::sources::{add_repo_card, auto_update_card, sources_card};

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct ReposState {
    #[serde(default)]
    pub sources: Vec<RepoSourceView>,
    #[serde(default)]
    pub catalog: Vec<CatalogItemView>,
    #[serde(default)]
    pub auto_update: bool,
    #[serde(default)]
    pub contracts_version: String,
    #[serde(default)]
    pub updates_available: usize,
    #[serde(default)]
    pub updating_plugins: Vec<String>,
    pub update_progress: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct RepoAuthMethodView {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct RepoAuthView {
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    #[serde(default)]
    pub methods: Vec<RepoAuthMethodView>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum RepoAuthStateView {
    #[default]
    None,
    SignedOut,
    PendingDevice {
        #[serde(default)]
        user_code: String,
        #[serde(default)]
        verification_uri: String,
        #[serde(default)]
        verification_uri_complete: Option<String>,
    },
    SignedIn {
        #[serde(default)]
        method_label: String,
        #[serde(default)]
        identity: Option<String>,
    },
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct RepoSourceView {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub owner: String,
    pub url: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub plugin_count: usize,
    #[serde(default)]
    pub auth: Option<RepoAuthView>,
    #[serde(default)]
    pub auth_state: RepoAuthStateView,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct CatalogItemView {
    pub id: String,
    pub name: String,
    #[serde(skip)]
    pub display_name: Option<String>,
    pub version: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub provides: Vec<String>,
    #[serde(default)]
    pub requires: Vec<String>,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub source_url: String,
    #[serde(default)]
    pub wasm_url: String,
    #[serde(default)]
    pub installed_version: Option<String>,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub min_contracts_version: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub repo_id: String,
    #[serde(default)]
    pub repo_name: String,
    #[serde(default)]
    pub repo_owner: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub persisted_wasm: bool,
    #[serde(default)]
    pub icon: Option<String>,
}

pub(crate) async fn load<H: Host>(host: &H) -> Option<ReposState> {
    let data = host
        .call(services::PLUGIN_REPOS, "get_state", Value::Null)
        .await
        .ok()?;
    let mut state: ReposState = serde_json::from_value(data).ok()?;
    catalog::prepare(&mut state.catalog);
    Some(state)
}

pub(crate) fn repos_section(repos: &ReposState) -> Vec<UiNode> {
    let mut rows = vec![crate::art::display("Repositories", 32, false, None)];
    if !repos.contracts_version.is_empty() {
        rows.push(nodes::text(
            format!("Host contracts v{}", repos.contracts_version),
            TextSize::Sm,
            UiTone::Muted,
        ));
    }
    rows.extend([
        add_repo_card(),
        sources_card(&repos.sources),
        auto_update_card(repos),
    ]);
    rows
}

pub(super) fn colored_icon_tile(icon: &str, bg: &str, border: &str, fg: &str, size: u16) -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            width: Some(size),
            height: Some(size),
            radius: Some(size * 27 / 100),
            border: Some(BorderSide::All),
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            colors: Some(NodeColors {
                bg: Some(bg.to_owned()),
                border: Some(border.to_owned()),
                hover_bg: None,
                hover_border: None,
                text: None,
                hover_text: None,
            }),
            ..NodeStyle::default()
        },
        vec![UiNode::Icon {
            name: icon.to_owned(),
            size: Some(size * 65 / 100),
            tone: UiTone::Default,
            color: Some(fg.to_owned()),
        }],
    )
}

pub(super) fn color_pill(label: &str, bg: &str, border: &str, fg: &str) -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            padding_x: Some(8),
            padding_y: Some(2),
            radius: Some(99),
            border: Some(BorderSide::All),
            colors: Some(NodeColors {
                bg: Some(bg.to_owned()),
                border: Some(border.to_owned()),
                hover_bg: None,
                hover_border: None,
                text: None,
                hover_text: None,
            }),
            ..NodeStyle::default()
        },
        vec![UiNode::RichText {
            value: label.to_owned(),
            size: TextSize::Xs,
            tone: UiTone::Default,
            bold: true,
            mono: false,
            truncate: false,
            color: Some(fg.to_owned()),
            size_px: Some(10),
            weight: Some(FontWeightSpec::Semibold),
        }],
    )
}

pub(crate) fn is_updating(repos: Option<&ReposState>, plugin_id: &str) -> bool {
    repos.is_some_and(|state| state.updating_plugins.iter().any(|id| id == plugin_id))
}

pub(crate) fn catalog_action(item: &CatalogItemView, updating: bool) -> UiNode {
    let payload = json!({ "plugin_id": &item.id, "repo_id": &item.repo_id });
    match item.status.as_str() {
        "incompatible" => nodes::badge(
            format!("Requires host v{}", item.min_contracts_version),
            UiTone::Warning,
        ),
        "update_available" => Action::new(
            &format!("repo-update-{}", item.id),
            SERVICE,
            "install_repo_plugin",
        )
        .icon("download")
        .label(&format!("Update v{}", item.version))
        .variant(ButtonVariant::Primary)
        .loading(updating)
        .payload(payload)
        .build(),
        "installed" => nodes::row(
            6,
            vec![
                nodes::badge("Installed", UiTone::Success),
                Action::new(
                    &format!("repo-reinstall-{}", item.id),
                    SERVICE,
                    "install_repo_plugin",
                )
                .icon("refresh-cw")
                .tooltip("Reinstall WASM from repo")
                .variant(ButtonVariant::Icon)
                .loading(updating)
                .payload(payload)
                .build(),
            ],
        ),
        _ => Action::new(
            &format!("repo-install-{}", item.id),
            SERVICE,
            "install_repo_plugin",
        )
        .icon("download")
        .label("Install")
        .variant(ButtonVariant::Primary)
        .loading(updating)
        .payload(payload)
        .build(),
    }
}


pub(super) fn empty_box(text: &str) -> UiNode {
    nodes::boxed(
        group_style(),
        vec![nodes::boxed(
            row_style(16, 16),
            vec![nodes::text(text, TextSize::Sm, UiTone::Muted)],
        )],
    )
}

pub(super) fn group_style() -> NodeStyle {
    NodeStyle {
        axis: Axis::Vertical,
        radius: Some(12),
        bg: Some(SurfaceBg::Card),
        border: Some(BorderSide::All),
        ..NodeStyle::default()
    }
}

pub(super) fn row_style(padding_x: u16, padding_y: u16) -> NodeStyle {
    NodeStyle {
        axis: Axis::Horizontal,
        align: Some(Align::Center),
        gap: Some(12),
        padding_x: Some(padding_x),
        padding_y: Some(padding_y),
        ..NodeStyle::default()
    }
}
