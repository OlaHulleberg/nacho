mod detail;
mod identity;

use identity::{ConfigureLink, PluginContext};
use std::collections::BTreeMap;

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
    #[serde(default)]
    plugin_icons: BTreeMap<String, String>,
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

pub(crate) async fn page<H: Host>(host: &H, studio: &StudioState) -> UiNode {
    let mut status = status(host).await;
    let mut view = state::load_plugins_view(host).await;
    let mut repos = repos_view::load(host).await;
    if let Some(data) = &mut repos
        && matches!(view.tab.as_str(), "updates" | "repos")
    {
        data.updates_settings = host
            .call("service.ui.shell", "list_extensions", Value::Null)
            .await
            .is_ok_and(|ext| {
                ext["settings_sections"]
                    .as_array()
                    .is_some_and(|sections| sections.iter().any(|s| s["id"] == "updates"))
            });
    }
    let ctx = identity::load_context(
        host,
        repos.as_mut(),
        std::mem::take(&mut status.plugin_icons),
    )
    .await;
    prepare_view(&mut view, repos.as_ref());
    let mut children = contents(
        &view,
        repos.as_ref(),
        &status,
        &ctx,
        studio.theme_mode != "light",
    );
    let progress = repos
        .as_ref()
        .and_then(|state| state.update_progress.as_ref());
    let message = studio
        .status_banner
        .as_deref()
        .or_else(|| repos.as_ref().and_then(|r| r.update_summary.as_deref()));
    if progress.is_none()
        && let Some(message) = message
    {
        children.insert(0, chat::banner(message));
    }
    let mut stage_children = vec![
        top_bar(&view, studio.sidebar_open),
        repos_view::tab_bar(&view, repos.as_ref(), status.plugins.len()),
    ];
    if !matches!(view.tab.as_str(), "repos" | "updates" | "local") {
        stage_children.push(repos_view::search(&view));
    }
    if let Some(crumb) = repos_view::breadcrumb(&view) {
        stage_children.push(crumb);
    }
    stage_children.push(list_scroll(&view, children));
    if let Some(id) = &view.detail {
        stage_children.push(detail::render(id, &view, repos.as_ref(), &status, &ctx));
    }
    nodes::stage(stage_children)
}

fn list_scroll(view: &PluginsViewState, children: Vec<UiNode>) -> UiNode {
    UiNode::Scroll {
        id: format!("plugins-{}-list", view.tab),
        style: NodeStyle {
            flex_grow: Some(1),
            padding_x: Some(24),
            padding_y: Some(24),
            ..Default::default()
        },
        mode: Default::default(),
        on_near_start: None,
        on_near_end: None,
        children: vec![nodes::centered(1080, 20, children)],
    }
}

fn prepare_view(view: &mut PluginsViewState, repos: Option<&ReposState>) {
    if let Some(state) = repos {
        if !state
            .catalog
            .iter()
            .any(|item| item.category == view.category)
        {
            view.category = "all".into();
        }
    } else if view.tab != "local" {
        view.tab = "installed".into();
        view.collection = None;
        view.category = "all".into();
    }
}

fn contents(
    view: &PluginsViewState,
    repos: Option<&ReposState>,
    status: &KernelStatus,
    ctx: &PluginContext,
    night: bool,
) -> Vec<UiNode> {
    if view.tab == "local" {
        return vec![
            crate::art::display("Load local WASM", 34, false, None),
            load_wasm_card(),
        ];
    }
    let mut rows = Vec::new();
    if let Some(state) = repos {
        match view.tab.as_str() {
            "repos" => return repos_view::repos_section(state),
            "updates" => return repos_view::updates(state),
            "installed" => {}
            "discover" if state.catalog.is_empty() => {
                rows = repos_view::browse(view, state, night);
            }
            _ => return repos_view::browse(view, state, night),
        }
    }
    let active = status.plugins.iter().filter(|row| is_active(row)).count();
    rows.extend(installed_section(
        status,
        view,
        ctx,
        status.plugins.len(),
        active,
    ));
    if repos.is_none() {
        rows.push(load_wasm_card());
        rows.insert(
            0,
            nodes::text(
                "Repository service unavailable. Installed and local plugins remain accessible.",
                TextSize::Sm,
                UiTone::Muted,
            ),
        );
    }
    rows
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
        .filter(|row| matches_filter(row, view, ctx))
        .collect();
    vec![
        crate::art::display("Installed", 28, false, None),
        nodes::text(
            "Includes built-in plugins and plugins loaded locally or from repositories.",
            TextSize::Sm,
            UiTone::Muted,
        ),
        toolbar(view, total, active_count, inactive_count),
        plugins_list(&filtered, ctx),
    ]
}

async fn status<H: Host>(host: &H) -> KernelStatus {
    host.call(
        services::KERNEL_CONTROL,
        "status",
        json!({"include_icons": true}),
    )
    .await
    .ok()
    .and_then(|value| serde_json::from_value(value).ok())
    .unwrap_or_default()
}

fn matches_filter(row: &PluginRow, view: &PluginsViewState, ctx: &PluginContext) -> bool {
    let state_ok = match view.filter.as_str() {
        "active" => is_active(row),
        "inactive" => !is_active(row),
        _ => true,
    };
    if !state_ok {
        return false;
    }
    let query = view.query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    ctx.name(&row.id).to_lowercase().contains(&query)
        || row.id.to_ascii_lowercase().contains(&query)
        || row
            .provides
            .iter()
            .any(|svc| svc.to_ascii_lowercase().contains(&query))
        || row
            .requires
            .iter()
            .any(|svc| svc.to_ascii_lowercase().contains(&query))
}

fn top_bar(view: &PluginsViewState, sidebar_open: bool) -> UiNode {
    let mut left = Vec::new();
    if !sidebar_open {
        left.push(UiNode::WindowControls);
    }
    left.push(nodes::bold("Customize", TextSize::Sm, UiTone::Default));
    let controls = vec![nodes::row(8, left), local_action(view)];
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            height: Some(52),
            padding_x: Some(20),
            gap: Some(12),
            border: Some(BorderSide::Bottom),
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            window_region: WindowRegion::Drag,
            ..Default::default()
        },
        controls,
    )
}

fn local_action(view: &PluginsViewState) -> UiNode {
    Action::new("plugins-tab-local", SERVICE, "set_plugin_tab")
        .icon("upload")
        .label("Load local WASM")
        .variant(if view.tab == "local" {
            ButtonVariant::Secondary
        } else {
            ButtonVariant::Ghost
        })
        .payload(json!({ "tab": "local" }))
        .build()
}

fn toolbar(view: &PluginsViewState, total: usize, active: usize, inactive: usize) -> UiNode {
    nodes::row(
        6,
        vec![
            filter_button("all", &format!("All ({total})"), &view.filter),
            filter_button("active", &format!("Active ({active})"), &view.filter),
            filter_button("inactive", &format!("Inactive ({inactive})"), &view.filter),
        ],
    )
}

fn filter_button(id: &str, label: &str, current: &str) -> UiNode {
    let selected = current == id || (id == "all" && current != "active" && current != "inactive");
    Action::new(
        &format!("plugins-filter-{id}"),
        SERVICE,
        "set_plugin_filter",
    )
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
        default_open: true,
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
    let (label_badge, _) = ctx.configuration(&row.id);
    let display = ctx.name(&row.id);
    let mut meta_parts = Vec::new();
    if !row.version.is_empty() {
        meta_parts.push(format!("v{}", row.version));
    }
    if let Some(label) = label_badge {
        meta_parts.push(label);
    }
    if let Some((badge_text, _)) = state_badge(row) {
        meta_parts.push(badge_text.to_owned());
    }
    let meta_row = nodes::row(
        6,
        vec![
            UiNode::StatusDot {
                tone: tone(row),
                size: Some(6),
            },
            nodes::text(meta_parts.join(" · "), TextSize::Xs, UiTone::Muted),
        ],
    );
    let mut info_lines = vec![
        nodes::bold(display, TextSize::Sm, UiTone::Default),
        meta_row,
    ];
    if let Some((detail, detail_tone)) = state_detail(row) {
        info_lines.push(nodes::text(detail, TextSize::Xs, detail_tone));
    }
    let info = UiNode::Clickable {
        id: format!("plugin-detail-{}", row.id),
        service: SERVICE.into(),
        plugin_id: ID.into(),
        active: false,
        action_id: "browse_plugins".into(),
        payload: json!({"detail":row.id}),
        context_menu: vec![removal_menu(row)],
        style: NodeStyle {
            axis: Axis::Vertical,
            gap: Some(3),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        children: info_lines,
    };
    let controls = state_action(row, "plugin-toggle");
    nodes::boxed(
        row_style(16, 12),
        vec![repos_view::icon_tile(ctx.icon(row), 32), info, controls],
    )
}

fn removal_menu(row: &PluginRow) -> nacho_contracts::ui::DropdownItem {
    nacho_contracts::ui::DropdownItem {
        id: format!("plugin-unload-{}", row.id),
        label: "Review removal".into(),
        icon: Some("trash".into()),
        tone: UiTone::Danger,
        service: SERVICE.into(),
        plugin_id: ID.into(),
        action_id: "browse_plugins".into(),
        payload: json!({"detail":row.id,"confirm_remove":true}),
        disabled: false,
        active: false,
        divider: Default::default(),
        detail: None,
        subtitle: None,
        badge: None,
        group: None,
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        pin: None,
    }
}

fn state_action(row: &PluginRow, prefix: &str) -> UiNode {
    let enable = is_disabled(row);
    Action::new(&format!("{prefix}-{}", row.id), SERVICE, "toggle_plugin")
        .label(if enable { "Enable" } else { "Disable" })
        .payload(json!({"plugin_id":row.id,"checked":enable}))
        .build()
}

fn fallback_icon(row: &PluginRow) -> &'static str {
    row.provides
        .iter()
        .find_map(
            |name| match name.strip_prefix("service.")?.split('.').next()? {
                "provider" => Some("zap"),
                "runtime" => Some("terminal"),
                "ui" => Some("panel-left"),
                "tools" => Some("file-code"),
                "projects" | "workspace" => Some("folder"),
                _ => None,
            },
        )
        .unwrap_or("puzzle")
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
        Some(("Active", UiTone::Success))
    } else if is_disabled(row) {
        Some(("Disabled", UiTone::Muted))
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
        return Some((
            format!("Waiting for: {}", missing.join(", ")),
            UiTone::Warning,
        ));
    }
    None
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
