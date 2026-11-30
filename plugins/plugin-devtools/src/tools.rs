use nacho_contracts::llm::ToolDef;
use nacho_contracts::services;
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, RegisterToolReq};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::docs;
use crate::host::{Host, HostError, call_void, decode};
use crate::manifest::{ID, SERVICE};
use crate::permissions::{self, PermissionPolicy, PermissionScope};
use crate::scaffold::{self, ScaffoldArgs};
use crate::tools_plugin::{self, ok_res};
use crate::tools_ui;

pub(crate) async fn sync_tools<H: Host>(host: &H) {
    let policy = permissions::load(host).await;
    unregister_tools(host).await;
    for def in enabled_tool_defs(&policy) {
        let req = RegisterToolReq {
            plugin_id: ID.to_owned(),
            service: SERVICE.to_owned(),
            def,
        };
        let _ = call_void(host, services::TOOLS, "register_tool", &req).await;
    }
}

pub(crate) async fn unregister_tools<H: Host>(host: &H) {
    let _ = host
        .call(
            services::TOOLS,
            "unregister_plugin",
            json!({ "plugin_id": ID }),
        )
        .await;
}

pub(crate) async fn invoke_tool<H: Host>(
    host: &H,
    request: InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    let scope = tool_scope(&request.tool_name).ok_or_else(|| {
        HostError::new(
            "unknown_tool",
            format!("plugin-devtools does not provide tool {}", request.tool_name),
        )
    })?;
    let policy = permissions::load(host).await;
    if !policy.allows(scope) {
        return Err(HostError::new(
            "permission_denied",
            format!(
                "tool '{}' is disabled by devtools permission scope '{}'",
                request.tool_name,
                scope.id()
            ),
        ));
    }
    dispatch_by_scope(host, scope, request).await
}

async fn dispatch_by_scope<H: Host>(
    host: &H,
    scope: PermissionScope,
    request: InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    match scope {
        PermissionScope::Inspect => dispatch_inspect(host, request).await,
        PermissionScope::LiveUi => dispatch_live_ui(host, request).await,
        PermissionScope::PluginToggle => dispatch_toggle(host, request).await,
        PermissionScope::PluginInstall => dispatch_install(host, request).await,
    }
}

async fn dispatch_inspect<H: Host>(
    host: &H,
    request: InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    match request.tool_name.as_str() {
        "nacho_docs" => run_docs(request.arguments),
        "plugin_list" => tools_plugin::plugin_list(host).await,
        "plugin_repo_list" => tools_plugin::plugin_repo_list(host).await,
        "ui_inspect" => tools_ui::ui_inspect(host).await,
        other => Err(HostError::new("unknown_tool", format!("unknown tool {other}"))),
    }
}

async fn dispatch_live_ui<H: Host>(
    host: &H,
    request: InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    match request.tool_name.as_str() {
        "ui_set_theme" => tools_ui::ui_set_theme(host, request.arguments).await,
        "ui_set_layout" => tools_ui::ui_set_layout(host, request.arguments).await,
        "ui_register_surface" => tools_ui::ui_register_surface(host, request.arguments).await,
        "ui_remove_surface" => tools_ui::ui_remove_surface(host, request.arguments).await,
        other => Err(HostError::new("unknown_tool", format!("unknown tool {other}"))),
    }
}

async fn dispatch_toggle<H: Host>(
    host: &H,
    request: InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    match request.tool_name.as_str() {
        "plugin_enable" => tools_plugin::plugin_toggle(host, true, request.arguments).await,
        "plugin_disable" => tools_plugin::plugin_toggle(host, false, request.arguments).await,
        "plugin_revert" => tools_plugin::plugin_revert(host, request.arguments).await,
        other => Err(HostError::new("unknown_tool", format!("unknown tool {other}"))),
    }
}

async fn dispatch_install<H: Host>(
    host: &H,
    request: InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    match request.tool_name.as_str() {
        "plugin_load_file" => tools_plugin::plugin_load_file(host, request.arguments).await,
        "plugin_load_wasm" => tools_plugin::plugin_load_wasm(host, request.arguments).await,
        "plugin_unload" => tools_plugin::plugin_unload(host, request.arguments).await,
        "plugin_repo_add" => tools_plugin::plugin_repo_add(host, request.arguments).await,
        "plugin_repo_refresh" => tools_plugin::plugin_repo_refresh(host, request.arguments).await,
        "plugin_install" => tools_plugin::plugin_install(host, request.arguments).await,
        "plugin_scaffold" => run_scaffold(host, &request.session_id, request.arguments).await,
        other => Err(HostError::new("unknown_tool", format!("unknown tool {other}"))),
    }
}

#[derive(Debug, Default, Deserialize)]
struct DocsArgs {
    #[serde(default)]
    topic: String,
}

fn run_docs(arguments: Value) -> Result<InvokeToolRes, HostError> {
    let args: DocsArgs = serde_json::from_value(arguments).unwrap_or_default();
    let data = docs::read_topic(&args.topic);
    let topic = data
        .get("topic")
        .and_then(Value::as_str)
        .unwrap_or("overview");
    Ok(ok_res(format!("Loaded Nacho docs ({topic})"), data))
}

async fn run_scaffold<H: Host>(
    host: &H,
    session_id: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let args: ScaffoldArgs = decode(arguments)?;
    let data = scaffold::run_scaffold(host, session_id, args).await?;
    let dir = data
        .get("directory")
        .and_then(Value::as_str)
        .unwrap_or("plugin");
    Ok(ok_res(format!("Scaffolded WASM plugin at {dir}"), data))
}

fn tool_scope(name: &str) -> Option<PermissionScope> {
    match name {
        "nacho_docs" | "plugin_list" | "plugin_repo_list" | "ui_inspect" => {
            Some(PermissionScope::Inspect)
        }
        "ui_set_theme" | "ui_set_layout" | "ui_register_surface" | "ui_remove_surface" => {
            Some(PermissionScope::LiveUi)
        }
        "plugin_enable" | "plugin_disable" | "plugin_revert" => {
            Some(PermissionScope::PluginToggle)
        }
        "plugin_load_file"
        | "plugin_load_wasm"
        | "plugin_unload"
        | "plugin_install"
        | "plugin_repo_add"
        | "plugin_repo_refresh"
        | "plugin_scaffold" => Some(PermissionScope::PluginInstall),
        _ => None,
    }
}

pub(crate) fn enabled_tool_defs(policy: &PermissionPolicy) -> Vec<ToolDef> {
    let mut defs = Vec::new();
    if policy.allows(PermissionScope::Inspect) {
        defs.extend(inspect_defs());
    }
    if policy.allows(PermissionScope::LiveUi) {
        defs.extend(live_ui_defs());
    }
    if policy.allows(PermissionScope::PluginToggle) {
        defs.extend(toggle_defs());
    }
    if policy.allows(PermissionScope::PluginInstall) {
        defs.extend(install_defs());
    }
    defs
}

fn tool(name: &str, description: &str, parameters: Value) -> ToolDef {
    ToolDef {
        name: name.to_owned(),
        description: description.to_owned(),
        parameters,
    }
}

pub(crate) fn inspect_defs() -> Vec<ToolDef> {
    vec![
        tool(
            "nacho_docs",
            "Read Nacho plugin authoring, WIT SDK, services, UiNode, slots, themes, and live UI recipes. You are running inside Nacho, a live hot-swappable Cordis microkernel where UI surfaces, themes, layouts, tools, and integrations are equal plugins (docs: https://github.com/OlaHulleberg/nacho/tree/main/docs). When asked to customize Nacho, live-edit the UI or theme, or build, load, toggle, or install plugins, call this first for exact contracts and recipes, use ui_* tools for instant live edits, or plugin_scaffold, a wasm32-wasip2 build, and plugin_load_file or plugin_load_wasm for stateful WASM plugins.",
            json!({
                "type": "object",
                "properties": {
                    "topic": {
                        "type": "string",
                        "description": "overview | plugins | ui | primitives | wit-sdk | services | events | slots-themes | ui-nodes | recipes"
                    }
                }
            }),
        ),
        tool(
            "plugin_list",
            "List all registered Nacho plugins, their active/disabled state, versions, provided services, and persisted WASM overrides.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool(
            "plugin_repo_list",
            "List configured plugin repositories and installable catalog plugins.",
            json!({ "type": "object", "properties": {} }),
        ),
        tool(
            "ui_inspect",
            "Inspect active Nacho UI surfaces, slots, additive extension slots, merged ThemePatch, and LayoutPatch.",
            json!({ "type": "object", "properties": {} }),
        ),
    ]
}

fn live_ui_defs() -> Vec<ToolDef> {
    vec![
        theme_def(),
        layout_def(),
        tool(
            "ui_register_surface",
            "Inject a live declarative UiNode surface into any Nacho slot (e.g. header_extra, sidebar_top, sidebar_footer, composer_top, status_bar).",
            json!({
                "type": "object",
                "properties": {
                    "surface_id": { "type": "string" },
                    "slot": { "type": "string" },
                    "priority": { "type": "integer" },
                    "root": { "type": "object", "description": "Valid UiNode JSON object" }
                },
                "required": ["surface_id", "slot", "root"]
            }),
        ),
        tool(
            "ui_remove_surface",
            "Remove a live declarative UI surface previously added via ui_register_surface.",
            json!({
                "type": "object",
                "properties": { "surface_id": { "type": "string" } },
                "required": ["surface_id"]
            }),
        ),
    ]
}

fn theme_def() -> ToolDef {
    tool(
        "ui_set_theme",
        "Apply a live ThemePatch (colors, mode, radius) to Nacho immediately without compiling.",
        json!({
            "type": "object",
            "properties": {
                "priority": { "type": "integer" },
                "mode": { "type": "string", "description": "dark | light" },
                "canvas": { "type": "string" },
                "surface": { "type": "string" },
                "panel": { "type": "string" },
                "hover": { "type": "string" },
                "code_bg": { "type": "string" },
                "user_bubble": { "type": "string" },
                "border": { "type": "string" },
                "text": { "type": "string" },
                "muted": { "type": "string" },
                "accent": { "type": "string" },
                "success": { "type": "string" },
                "warning": { "type": "string" },
                "danger": { "type": "string" },
                "radius": { "type": "integer" }
            }
        }),
    )
}

fn layout_def() -> ToolDef {
    tool(
        "ui_set_layout",
        "Apply a live LayoutPatch (sidebar_width, show_sidebar, show_inspector, use_system_titlebar) immediately.",
        json!({
            "type": "object",
            "properties": {
                "priority": { "type": "integer" },
                "show_sidebar": { "type": "boolean" },
                "show_inspector": { "type": "boolean" },
                "show_status_bar": { "type": "boolean" },
                "sidebar_width": { "type": "integer" },
                "inspector_width": { "type": "integer" },
                "use_system_titlebar": { "type": "boolean" }
            }
        }),
    )
}

fn toggle_defs() -> Vec<ToolDef> {
    vec![
        tool(
            "plugin_enable",
            "Enable a disabled plugin live in the Nacho kernel.",
            json!({
                "type": "object",
                "properties": { "plugin_id": { "type": "string" } },
                "required": ["plugin_id"]
            }),
        ),
        tool(
            "plugin_disable",
            "Disable an active plugin live in the Nacho kernel.",
            json!({
                "type": "object",
                "properties": { "plugin_id": { "type": "string" } },
                "required": ["plugin_id"]
            }),
        ),
        tool(
            "plugin_revert",
            "Clear a persisted WASM override for a plugin so it reverts to its bundled version.",
            json!({
                "type": "object",
                "properties": { "plugin_id": { "type": "string" } },
                "required": ["plugin_id"]
            }),
        ),
    ]
}

fn install_defs() -> Vec<ToolDef> {
    let mut defs = install_local_defs();
    defs.extend(install_repo_defs());
    defs
}

fn install_local_defs() -> Vec<ToolDef> {
    vec![
        tool(
            "plugin_scaffold",
            "Scaffold a ready-to-build wasm32-wasip2 Rust plugin crate (templates: ui_widget, theme, tool, minimal).",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "template": { "type": "string", "description": "ui_widget | theme | tool | minimal" },
                    "slot": { "type": "string", "description": "Target UI slot for ui_widget (default sidebar_footer)" },
                    "plugin_id": { "type": "string" },
                    "dir": { "type": "string" }
                },
                "required": ["name"]
            }),
        ),
        tool(
            "plugin_load_file",
            "Load or live hot-reload a compiled .wasm plugin component from a local filesystem path.",
            json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }),
        ),
        tool(
            "plugin_load_wasm",
            "Load or live hot-reload a compiled .wasm plugin component from base64 bytes.",
            json!({
                "type": "object",
                "properties": { "wasm_base64": { "type": "string" } },
                "required": ["wasm_base64"]
            }),
        ),
        tool(
            "plugin_unload",
            "Unload a plugin live and delete its persisted WASM override.",
            json!({
                "type": "object",
                "properties": { "plugin_id": { "type": "string" } },
                "required": ["plugin_id"]
            }),
        ),
    ]
}

fn install_repo_defs() -> Vec<ToolDef> {
    vec![
        tool(
            "plugin_install",
            "Install or update a plugin live from a configured plugin repository.",
            json!({
                "type": "object",
                "properties": {
                    "plugin_id": { "type": "string" },
                    "repo_id": { "type": "string" }
                },
                "required": ["plugin_id"]
            }),
        ),
        tool(
            "plugin_repo_add",
            "Add a plugin repository URL to Nacho.",
            json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string" },
                    "name": { "type": "string" }
                },
                "required": ["url"]
            }),
        ),
        tool(
            "plugin_repo_refresh",
            "Refresh configured plugin repository indexes.",
            json!({
                "type": "object",
                "properties": { "repo_id": { "type": "string" } }
            }),
        ),
    ]
}
