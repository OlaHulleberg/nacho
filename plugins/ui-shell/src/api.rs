use nacho_contracts::services;
use nacho_contracts::ui::{
    KeybindingScope, LayoutPatch, RegisterKeybindingsReq, RegisterUiProviderReq,
    SetLayoutPatchReq, UiActionReq, UiActionRes, UiKeybinding, UiSlot,
};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_void, decode, encode};
use crate::manifest::{ID, SERVICE};
use crate::render;
use crate::state::{self, CHANGES, CHAT, CLOSED};

pub(crate) const PRIORITY: i32 = 100;
const VIEWS: [&str; 3] = ["chat", "plugins", "settings"];
const DRAWERS: [&str; 3] = ["changes", "files", "agents"];

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    let request = RegisterUiProviderReq {
        id: "nacho.ui.shell.window-root".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        slot: UiSlot::WindowRoot,
        priority: PRIORITY,
    };
    let _ = call_void(host, services::UI, "register_provider", &request).await;
    let keybindings = RegisterKeybindingsReq {
        plugin_id: ID.to_owned(),
        bindings: vec![
            UiKeybinding {
                id: "nacho.ui.shell.toggle-sidebar".to_owned(),
                plugin_id: ID.to_owned(),
                chord: "cmd+b".to_owned(),
                scope: KeybindingScope::Global,
                service: SERVICE.to_owned(),
                action_id: "toggle_sidebar".to_owned(),
                payload: json!({}),
                priority: 0,
            },
            UiKeybinding {
                id: "nacho.ui.shell.close-drawer".to_owned(),
                plugin_id: ID.to_owned(),
                chord: "escape".to_owned(),
                scope: KeybindingScope::Global,
                service: SERVICE.to_owned(),
                action_id: "close_drawer".to_owned(),
                payload: json!({}),
                priority: 0,
            },
        ],
    };
    let _ = call_void(host, services::UI, "register_keybindings", &keybindings).await;
    if let Ok(studio) = state::load(host).await {
        push_layout_patch(host, studio.use_system_titlebar).await;
    }
    Ok(())
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != SERVICE {
        return Err(unknown(service, method));
    }
    match method {
        "render_ui" => render::render(host).await,
        "ui_action" => ui_action(host, decode(input)?).await,
        _ => Err(unknown(service, method)),
    }
}

async fn ui_action<H: Host>(host: &H, request: UiActionReq) -> Result<Value, HostError> {
    let response = match request.action_id.as_str() {
        "toggle_sidebar" => toggle_sidebar(host).await?,
        "set_view" => set_view(host, &request.payload).await?,
        "toggle_drawer" => toggle_drawer(host, &request.payload).await?,
        "toggle_panel" => toggle_panel(host).await?,
        "close_drawer" => close_drawer(host).await?,
        "dismiss_banner" => dismiss_banner(host).await?,
        "set_system_titlebar" => set_system_titlebar(host, &request.payload).await?,
        other => failed(format!("unsupported action {other}")),
    };
    encode(&response)
}

async fn toggle_sidebar<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    studio.sidebar_open = !studio.sidebar_open;
    persist(host, &studio).await?;
    Ok(done(json!({ "sidebar_open": studio.sidebar_open })))
}

async fn set_view<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(view) = state::payload_string(payload, "view") else {
        return Ok(failed("missing view".to_owned()));
    };
    if !VIEWS.contains(&view.as_str()) {
        return Ok(failed(format!("unknown view {view}")));
    }
    let mut studio = state::load(host).await?;
    studio.active_view = view.clone();
    studio.selected_file = None;
    persist(host, &studio).await?;
    Ok(done(json!({ "active_view": view })))
}

async fn toggle_drawer<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(target) = state::payload_string(payload, "drawer") else {
        return Ok(failed("missing drawer".to_owned()));
    };
    if !DRAWERS.contains(&target.as_str()) {
        return Ok(failed(format!("unknown drawer {target}")));
    }
    let mut studio = state::load(host).await?;
    studio.drawer = if studio.drawer == target {
        CLOSED.to_owned()
    } else {
        target
    };
    studio.active_view = CHAT.to_owned();
    persist(host, &studio).await?;
    Ok(done(json!({ "drawer": studio.drawer })))
}

async fn toggle_panel<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    studio.drawer = if DRAWERS.contains(&studio.drawer.as_str()) {
        CLOSED.to_owned()
    } else {
        CHANGES.to_owned()
    };
    studio.active_view = CHAT.to_owned();
    persist(host, &studio).await?;
    Ok(done(json!({ "drawer": studio.drawer })))
}

async fn close_drawer<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    studio.drawer = CLOSED.to_owned();
    persist(host, &studio).await?;
    Ok(done(Value::Null))
}

async fn dismiss_banner<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    studio.status_banner = None;
    persist(host, &studio).await?;
    Ok(done(Value::Null))
}

async fn set_system_titlebar<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    let next = payload
        .get("checked")
        .and_then(Value::as_bool)
        .unwrap_or(!studio.use_system_titlebar);
    studio.use_system_titlebar = next;
    state::save(host, &studio).await?;
    push_layout_patch(host, next).await;
    state::emit_updated(host).await?;
    Ok(done(json!({ "use_system_titlebar": next })))
}

async fn push_layout_patch<H: Host>(host: &H, use_system_titlebar: bool) {
    let req = SetLayoutPatchReq {
        plugin_id: ID.to_owned(),
        priority: PRIORITY,
        patch: LayoutPatch {
            use_system_titlebar: Some(use_system_titlebar),
            ..LayoutPatch::default()
        },
    };
    let _ = call_void(host, services::UI, "set_layout_patch", &req).await;
}

async fn persist<H: Host>(host: &H, studio: &state::StudioState) -> Result<(), HostError> {
    state::save(host, studio).await?;
    state::emit_updated(host).await
}

fn done(data: Value) -> UiActionRes {
    UiActionRes {
        ok: true,
        message: None,
        data,
    }
}

fn failed(message: String) -> UiActionRes {
    UiActionRes {
        ok: false,
        message: Some(message),
        data: Value::Null,
    }
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}