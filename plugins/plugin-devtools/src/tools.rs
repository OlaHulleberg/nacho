use nacho_contracts::llm::ToolDef;
use nacho_contracts::permissions::{PermissionReq, RegisterPermissionReq};
use nacho_contracts::services;
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, RegisterToolReq};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::docs;
use crate::scaffold::{self, ScaffoldArgs};
use crate::tools_plugin::{self, ok_res};
use crate::tools_ui;
use crate::host::{Host, HostError, call_void, decode};
use crate::manifest::{ID, SERVICE};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PermissionScope {
    Inspect,
    LiveUi,
    PluginToggle,
    PluginInstall,
}

impl PermissionScope {
    pub(crate) const ALL: [Self; 4] = [
        Self::Inspect,
        Self::LiveUi,
        Self::PluginToggle,
        Self::PluginInstall,
    ];

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Inspect => "inspect",
            Self::LiveUi => "live_ui",
            Self::PluginToggle => "plugin_toggle",
            Self::PluginInstall => "plugin_install",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Inspect => "Inspect & Docs",
            Self::LiveUi => "Live UI & Themes",
            Self::PluginToggle => "Toggle & Revert Plugins",
            Self::PluginInstall => "Build, Load & Install Plugins",
        }
    }

    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::Inspect => "Read plugin status, UI tree, repos, and Nacho plugin documentation.",
            Self::LiveUi => {
                "Apply live themes, layouts, and declarative UI surfaces without restarting."
            }
            Self::PluginToggle => "Enable, disable, or revert installed plugins at runtime.",
            Self::PluginInstall => "Scaffold, hot-load, reload, unload, and install WASM plugins.",
        }
    }
}


pub(crate) async fn register_tools<H: Host>(host: &H) {
    for (order, scope) in PermissionScope::ALL.into_iter().enumerate() {
        let mut req = RegisterPermissionReq::tool_gate(
            ID,
            "Devtools",
            &format!("devtools.{}", scope.id()),
            scope.label(),
            order as i32,
        );
        req.spec.description = scope.description().into();
        let _ = crate::host::call_void(
            host,
            nacho_contracts::services::PERMISSIONS,
            "register",
            &req,
        )
        .await;
    }
    for def in tool_defs() {
        let Some(scope) = tool_scope(&def.name) else { continue };
        let req = RegisterToolReq {
            required_permission: Some(PermissionReq::enabled(&format!("devtools.{}", scope.id()))),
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
        "plugin_enable" | "plugin_disable" | "plugin_revert" => Some(PermissionScope::PluginToggle),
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

fn tool_defs() -> Vec<ToolDef> {
    [
        inspect_defs(),
        live_ui_defs(),
        toggle_defs(),
        install_defs(),
    ]
    .concat()
}

fn tool(name: &str, description: &str, parameters: Value) -> ToolDef {
    ToolDef {
        name: name.to_owned(),
        description: description.to_owned(),
        parameters,
    }
}

fn inspect_defs() -> Vec<ToolDef> {
    vec![
        tool(
            "nacho_docs",
            "Call first when customizing Nacho, live-editing UI/themes, or building/loading/toggling plugins. Reads Nacho Core/Framework/Plugin architecture, WIT SDK, services, ui-shell extensions, and recipes.",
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
            "Inspect active Nacho root UI surfaces, ui-shell extensions and slots, merged ThemePatch, and LayoutPatch.",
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
        "Apply a live window chrome LayoutPatch (use_system_titlebar) immediately.",
        json!({
            "type": "object",
            "properties": {
                "priority": { "type": "integer" },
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
