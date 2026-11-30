use std::collections::BTreeMap;

use nacho_contracts::providers::{ProviderPreset, ProviderStateRes};
use nacho_contracts::runtime::{ListRuntimesRes, RuntimeTarget};
use nacho_contracts::services;
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode,
    UiTone, WindowRegion,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::chat;
use crate::host::Host;
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action};
use crate::repos_view::{self, CatalogItemView, ReposState};
use crate::state::{self, PluginsViewState, StudioState};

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
    requires: Vec<String>,
    #[serde(default)]
    state: Value,
}

struct PluginContext {
    providers: BTreeMap<String, ProviderPreset>,
    runtimes: BTreeMap<String, RuntimeTarget>,
    catalog: BTreeMap<String, CatalogItemView>,
}

enum ConfigureLink {
    Provider(String),
    Runtime,
}

pub(crate) async fn page<H: Host>(host: &H, studio: &StudioState) -> UiNode {
    let status = status(host).await;
    let view = state::load_plugins_view(host).await;
    let repos = repos_view::load(host).await;
    let ctx = load_context(host, repos.as_ref()).await;
    let total = status.plugins.len();
    let active_count = status.plugins.iter().filter(|row| is_active(row)).count();
    let mut children = Vec::new();
    if let Some(message) = &studio.status_banner {
        children.push(chat::banner(message));
    }
    if let Some(repo_state) = repos.as_ref() {
        children.push(repos_view::tabs_bar(&view, total, repo_state));
        match repos_view::active_tab(&view) {
            "browse" => children.extend(repos_view::browse_section(&view, repo_state)),
            "repos" => children.extend(repos_view::repos_section(repo_state)),
            _ => children.extend(installed_section(&status, &view, &ctx, total, active_count)),
        }
    } else {
        children.extend(installed_section(&status, &view, &ctx, total, active_count));
    }
    let scroll = UiNode::Scroll {
        id: "plugins-scroll".to_owned(),
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            padding_x: Some(32),
            padding_y: Some(24),
            animation: Some(nodes::fade_in()),
            ..NodeStyle::default()
        },
        mode: nacho_contracts::ui::ScrollMode::Standard,
        on_near_start: None,
        on_near_end: None,
        children: vec![nodes::centered(860, 18, children)],
    };
    nodes::stage(vec![
        top_bar(active_count, total, studio.sidebar_open),
        scroll,
    ])
}

fn installed_section(
    status: &KernelStatus,
    view: &PluginsViewState,
    ctx: &PluginContext,
    total: usize,
    active_count: usize,
) -> Vec<UiNode> {
    let inactive_count = total.saturating_sub(active_count);
    let filtered: Vec<&PluginRow> = status
        .plugins
        .iter()
        .filter(|row| matches_filter(row, view))
        .collect();
    vec![
        toolbar(view, total, active_count, inactive_count),
        load_wasm_card(),
        plugins_list(&filtered, ctx),
    ]
}

async fn status<H: Host>(host: &H) -> KernelStatus {
    host.call(services::KERNEL_CONTROL, "status", Value::Null)
        .await
        .ok()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

async fn load_context<H: Host>(host: &H, repos: Option<&ReposState>) -> PluginContext {
    let providers = host
        .call(services::PROVIDERS, "get_state", Value::Null)
        .await
        .ok()
        .and_then(|value| serde_json::from_value::<ProviderStateRes>(value).ok())
        .map(|state| {
            state
                .providers
                .into_iter()
                .filter(|preset| !preset.plugin_id.is_empty())
                .map(|preset| (preset.plugin_id.clone(), preset))
                .collect()
        })
        .unwrap_or_default();
    let runtimes = host
        .call(services::RUNTIMES, "list", Value::Null)
        .await
        .ok()
        .and_then(|value| serde_json::from_value::<ListRuntimesRes>(value).ok())
        .map(|listed| {
            listed
                .runtimes
                .into_iter()
                .filter(|target| !target.plugin_id.is_empty())
                .map(|target| (target.plugin_id.clone(), target))
                .collect()
        })
        .unwrap_or_default();
    let catalog = repos
        .map(|state| {
            state
                .catalog
                .iter()
                .map(|item| (item.id.clone(), item.clone()))
                .collect()
        })
        .unwrap_or_default();
    PluginContext {
        providers,
        runtimes,
        catalog,
    }
}

fn matches_filter(row: &PluginRow, view: &PluginsViewState) -> bool {
    let state_ok = match view.filter.as_str() {
        "active" => is_active(row),
        "inactive" => !is_active(row),
        _ => true,
    };
    if !state_ok {
        return false;
    }
    let query = view.query.trim().to_ascii_lowercase();
    if query.is_empty() {
        return true;
    }
    row.id.to_ascii_lowercase().contains(&query)
        || row
            .provides
            .iter()
            .any(|svc| svc.to_ascii_lowercase().contains(&query))
        || row
            .requires
            .iter()
            .any(|svc| svc.to_ascii_lowercase().contains(&query))
}

fn top_bar(active: usize, total: usize, sidebar_open: bool) -> UiNode {
    let mut left_items = Vec::new();
    if !sidebar_open {
        left_items.push(UiNode::WindowControls);
    }
    left_items.push(nodes::bold("Plugins", TextSize::Sm, UiTone::Default));
    let badge_tone = if active == total && total > 0 {
        UiTone::Success
    } else if total > 0 {
        UiTone::Warning
    } else {
        UiTone::Muted
    };
    left_items.push(nodes::badge(format!("{active} / {total} active"), badge_tone));
    let back = Action::new("plugins-back", "service.ui.shell", "set_view")
        .icon("x")
        .tooltip("Back to conversation")
        .variant(ButtonVariant::Icon)
        .payload(json!({ "view": "chat" }))
        .build();
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            height: Some(46),
            padding_x: Some(18),
            border: Some(BorderSide::Bottom),
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            window_region: WindowRegion::Drag,
            ..NodeStyle::default()
        },
        vec![nodes::row(8, left_items), back],
    )
}

fn toolbar(
    view: &PluginsViewState,
    total: usize,
    active_count: usize,
    inactive_count: usize,
) -> UiNode {
    let search = UiNode::TextInput {
        field_id: "plugins_search".to_owned(),
        placeholder: "Filter plugins by id or service...".to_owned(),
        value: view.query.clone(),
        icon: Some("search".to_owned()),
        shortcut_hint: None,
        masked: false,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        submit_action: Some("set_plugin_search".to_owned()),
    };
    let search_wrap = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![search],
    );
    let pills = nodes::row(
        6,
        vec![
            filter_button("all", &format!("All ({total})"), &view.filter),
            filter_button("active", &format!("Active ({active_count})"), &view.filter),
            filter_button("inactive", &format!("Off ({inactive_count})"), &view.filter),
        ],
    );
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(10),
            ..NodeStyle::default()
        },
        vec![search_wrap, pills],
    )
}

fn filter_button(id: &str, label: &str, current: &str) -> UiNode {
    let selected = current == id || (id == "all" && current != "active" && current != "inactive");
    Action::new(&format!("plugins-filter-{id}"), SERVICE, "set_plugin_filter")
        .label(label)
        .variant(if selected {
            ButtonVariant::Secondary
        } else {
            ButtonVariant::Ghost
        })
        .payload(json!({ "filter": id }))
        .build()
}

fn load_wasm_card() -> UiNode {
    let row = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(8),
            padding_x: Some(16),
            padding_y: Some(12),
            radius: Some(12),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            ..NodeStyle::default()
        },
        vec![
            nodes::text(
                "Load a local wasm32-wasip2 component or hot-reload an existing plugin by manifest ID.",
                TextSize::Xs,
                UiTone::Muted,
            ),
            load_wasm_controls(),
        ],
    );
    UiNode::Collapsible {
        id: "plugins-load-wasm".to_owned(),
        title: "Load or hot-reload local WASM plugin".to_owned(),
        subtitle: None,
        trailing: None,
        icon: Some("plus".to_owned()),
        tone: UiTone::Muted,
        default_open: false,
        live: false,
        children: vec![row],
    }
}

fn load_wasm_controls() -> UiNode {
    let input_wrap = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![UiNode::TextInput {
            field_id: "plugin_wasm_path".to_owned(),
            placeholder: "/path/to/plugin.wasm".to_owned(),
            value: String::new(),
            icon: Some("file-code".to_owned()),
            shortcut_hint: None,
            masked: false,
            service: SERVICE.to_owned(),
            plugin_id: ID.to_owned(),
            submit_action: Some("load_plugin_file".to_owned()),
        }],
    );
    let submit = Action::new("plugins-load-submit", SERVICE, "load_plugin_file")
        .icon("plus")
        .label("Load / Reload")
        .variant(ButtonVariant::Secondary)
        .fields(&["plugin_wasm_path"])
        .build();
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(8),
            align: Some(Align::Center),
            ..NodeStyle::default()
        },
        vec![input_wrap, submit],
    )
}

fn plugins_list(rows: &[&PluginRow], ctx: &PluginContext) -> UiNode {
    if rows.is_empty() {
        return nodes::boxed(
            group_style(),
            vec![nodes::boxed(
                row_style(16, 16),
                vec![nodes::text(
                    "No plugins match the current filter.",
                    TextSize::Sm,
                    UiTone::Muted,
                )],
            )],
        );
    }
    let mut items = Vec::new();
    for (idx, row) in rows.iter().enumerate() {
        if idx > 0 {
            items.push(UiNode::Divider);
        }
        items.push(plugin_row(row, ctx));
    }
    nodes::boxed(group_style(), items)
}

fn plugin_row(row: &PluginRow, ctx: &PluginContext) -> UiNode {
    let (icon_name, label_badge, configure_link) = resolve_meta(row, ctx);
    let mut title_items = vec![
        UiNode::StatusDot {
            tone: tone(row),
            size: Some(6),
        },
        nodes::bold(row.id.as_str(), TextSize::Sm, UiTone::Default),
    ];
    if let Some(label) = label_badge {
        title_items.push(nodes::badge(label, UiTone::Accent));
    }
    if !row.version.is_empty() {
        title_items.push(nodes::badge(format!("v{}", row.version), UiTone::Muted));
    }
    if let Some((badge_text, badge_tone)) = state_badge(row) {
        title_items.push(nodes::badge(badge_text, badge_tone));
    }
    let mut info_lines = vec![
        nodes::row(6, title_items),
        nodes::text(services_summary(row), TextSize::Xs, UiTone::Muted),
    ];
    if let Some((detail, detail_tone)) = state_detail(row) {
        info_lines.push(nodes::text(detail, TextSize::Xs, detail_tone));
    }
    let info = nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(3),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        info_lines,
    );
    let controls = row_controls(row, configure_link, ctx.catalog.get(&row.id));
    nodes::boxed(
        row_style(16, 12),
        vec![icon_tile(&icon_name), info, controls],
    )
}

fn row_repo_controls(row: &PluginRow, catalog: Option<&CatalogItemView>, items: &mut Vec<UiNode>) {
    let Some(entry) = catalog else {
        return;
    };
    if entry.status == "update_available" {
        items.push(
            Action::new(
                &format!("plugin-update-{}", row.id),
                SERVICE,
                "install_repo_plugin",
            )
            .icon("download")
            .label(&format!("Update v{}", entry.version))
            .variant(ButtonVariant::Primary)
            .payload(json!({ "plugin_id": &row.id, "repo_id": &entry.repo_id }))
            .build(),
        );
    }
    if entry.persisted_wasm {
        items.push(
            Action::new(
                &format!("plugin-revert-{}", row.id),
                SERVICE,
                "revert_plugin",
            )
            .icon("rotate-ccw")
            .tooltip("Clear persisted WASM override")
            .variant(ButtonVariant::Icon)
            .payload(json!({ "plugin_id": &row.id }))
            .build(),
        );
    }
}

fn row_controls(
    row: &PluginRow,
    configure_link: Option<ConfigureLink>,
    catalog: Option<&CatalogItemView>,
) -> UiNode {
    let mut items = Vec::new();
    row_repo_controls(row, catalog, &mut items);
    if let Some(link) = configure_link {
        let payload = match link {
            ConfigureLink::Provider(provider_id) => {
                json!({ "tab": "models", "provider_id": provider_id })
            }
            ConfigureLink::Runtime => json!({ "tab": "runtimes" }),
        };
        items.push(
            Action::new(
                &format!("plugin-config-{}", row.id),
                SERVICE,
                "set_settings_tab",
            )
            .label("Configure")
            .variant(ButtonVariant::Ghost)
            .payload(payload)
            .build(),
        );
    }
    items.push(UiNode::ToggleSwitch {
        id: format!("plugin-toggle-{}", row.id),
        label: None,
        checked: is_active(row),
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "toggle_plugin".to_owned(),
        payload: json!({ "plugin_id": &row.id }),
    });
    items.push(
        Action::new(
            &format!("plugin-unload-{}", row.id),
            SERVICE,
            "unload_plugin",
        )
        .icon("trash")
        .tooltip("Unload plugin")
        .variant(ButtonVariant::Icon)
        .payload(json!({ "plugin_id": &row.id }))
        .build(),
    );
    nodes::row(8, items)
}

fn resolve_meta(
    row: &PluginRow,
    ctx: &PluginContext,
) -> (String, Option<String>, Option<ConfigureLink>) {
    if let Some(provider) = ctx.providers.get(&row.id) {
        let icon = provider
            .icon
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "zap".to_owned());
        return (
            icon,
            Some(provider.label.clone()),
            Some(ConfigureLink::Provider(provider.id.clone())),
        );
    }
    if let Some(runtime) = ctx.runtimes.get(&row.id) {
        let icon = if runtime.icon.trim().is_empty() {
            "laptop".to_owned()
        } else {
            runtime.icon.clone()
        };
        return (icon, Some(runtime.label.clone()), Some(ConfigureLink::Runtime));
    }
    (fallback_icon(row).to_owned(), None, None)
}

fn fallback_icon(row: &PluginRow) -> &'static str {
    let id = row.id.as_str();
    if id.starts_with("nacho.provider.") || id == "nacho.providers" || id == "nacho.llm" {
        "zap"
    } else if id.starts_with("nacho.runtime.") {
        "laptop"
    } else if id.starts_with("nacho.ui.") {
        "panel-left"
    } else if id.contains("github") || id.contains("swarm") || id.contains("orchestration") {
        "git-branch"
    } else if id.contains("tools") || id.contains("codemode") || id.contains("exec") {
        "file-code"
    } else if id.contains("projects") || id.contains("workspace") {
        "folder"
    } else if id.contains("host.") || id.contains("rpc") {
        "sliders-horizontal"
    } else if id.contains("loop") {
        "bot"
    } else {
        "puzzle"
    }
}

fn is_active(row: &PluginRow) -> bool {
    row.state.as_str() == Some("Active")
}

fn is_disabled(row: &PluginRow) -> bool {
    row.state.as_str() == Some("Disabled")
}

fn pending_missing(row: &PluginRow) -> Option<Vec<String>> {
    row.state
        .get("Pending")
        .and_then(|pending| pending.get("missing"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
}

fn failed_reason(row: &PluginRow) -> Option<&str> {
    row.state.get("Failed").and_then(Value::as_str)
}

fn state_badge(row: &PluginRow) -> Option<(&'static str, UiTone)> {
    if is_active(row) {
        None
    } else if is_disabled(row) {
        Some(("Off", UiTone::Muted))
    } else if failed_reason(row).is_some() {
        Some(("Failed", UiTone::Danger))
    } else {
        Some(("Pending", UiTone::Warning))
    }
}

fn state_detail(row: &PluginRow) -> Option<(String, UiTone)> {
    if let Some(reason) = failed_reason(row) {
        return Some((format!("Error: {reason}"), UiTone::Danger));
    }
    if let Some(missing) = pending_missing(row)
        && !missing.is_empty()
    {
        return Some((format!("Waiting for: {}", missing.join(", ")), UiTone::Warning));
    }
    None
}

fn services_summary(row: &PluginRow) -> String {
    let provides = if row.provides.is_empty() {
        "Provides: none".to_owned()
    } else {
        format!("Provides: {}", row.provides.join(", "))
    };
    if row.requires.is_empty() {
        provides
    } else {
        format!("{provides} · Requires: {}", row.requires.join(", "))
    }
}

fn group_style() -> NodeStyle {
    NodeStyle {
        axis: Axis::Vertical,
        radius: Some(12),
        bg: Some(SurfaceBg::Card),
        border: Some(BorderSide::All),
        ..NodeStyle::default()
    }
}

fn row_style(padding_x: u16, padding_y: u16) -> NodeStyle {
    NodeStyle {
        axis: Axis::Horizontal,
        align: Some(Align::Center),
        gap: Some(12),
        padding_x: Some(padding_x),
        padding_y: Some(padding_y),
        ..NodeStyle::default()
    }
}

fn icon_tile(name: &str) -> UiNode {
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            width: Some(32),
            height: Some(32),
            radius: Some(8),
            bg: Some(SurfaceBg::Hover),
            border: Some(BorderSide::All),
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            ..NodeStyle::default()
        },
        vec![nodes::icon(name, 14, UiTone::Muted)],
    )
}

fn tone(row: &PluginRow) -> UiTone {
    if failed_reason(row).is_some() {
        UiTone::Danger
    } else if is_active(row) {
        UiTone::Success
    } else if is_disabled(row) {
        UiTone::Muted
    } else {
        UiTone::Warning
    }
}
