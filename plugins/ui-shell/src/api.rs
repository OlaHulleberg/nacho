use nacho_contracts::services;
use nacho_contracts::ui::{
    KeybindingScope, LayoutPatch, RegisterKeybindingsReq, RegisterUiProviderReq,
    SetLayoutPatchReq, UiActionReq, UiActionRes, UiKeybinding,
};
use serde_json::{Value, json};

use crate::extensions::{
    self, DrawerTabExtension, NS_DRAWERS, NS_SETTINGS, NS_SLOT_PROVIDERS, NS_SLOT_SURFACES,
    NS_VIEWS, RenderSlotReq, RenderSlotRes, SettingsSectionExtension, SlotProvider, SlotSurface,
    ViewExtension,
};
use crate::history;
use crate::host::{Host, HostError, call_void, decode, encode};
use crate::manifest::{ID, SERVICE};
use crate::render;
use crate::state::{self, CHANGES, CHAT, CLOSED};

pub(crate) const PRIORITY: i32 = 100;
pub(crate) const BUILTIN_VIEWS: [&str; 3] = ["chat", "plugins", "settings"];

pub(crate) async fn mount<H: Host>(host: &H, scoped_invalidation: bool) -> Result<(), HostError> {
    let request = RegisterUiProviderReq {
        id: "nacho.ui.shell.window-root".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        priority: PRIORITY,
        scoped_invalidation,
    };
    call_void(host, services::UI, "register_provider", &request).await?;
    let keybindings = RegisterKeybindingsReq {
        plugin_id: ID.to_owned(),
        bindings: default_keybindings(),
    };
    let _ = call_void(host, services::UI, "register_keybindings", &keybindings).await;
    if let Ok(studio) = state::load(host).await {
        push_layout_patch(host, studio.use_system_titlebar).await;
    }
    Ok(())
}

fn default_keybindings() -> Vec<UiKeybinding> {
    vec![
        shortcut("cmd+shift+f", "toggle_focus", json!({})),
        shortcut(
            "cmd+,",
            "set_view",
            json!({"view":"settings", "tab":"appearance"}),
        ),
        scoped_shortcut(
            "nacho.ui.shell.toggle-sidebar",
            "cmd+b",
            KeybindingScope::Global,
            "toggle_sidebar",
            json!({}),
        ),
        scoped_shortcut(
            "nacho.ui.shell.close-drawer",
            "escape",
            KeybindingScope::Global,
            "close_drawer",
            json!({}),
        ),
        shortcut("mouse_back", "navigate_back", json!({})),
        shortcut("mouse_forward", "navigate_forward", json!({})),
        scoped_shortcut(
            "nacho.ui.shell.navigate_back_key",
            "alt+left",
            KeybindingScope::OutsideInputs,
            "navigate_back",
            json!({}),
        ),
        scoped_shortcut(
            "nacho.ui.shell.navigate_forward_key",
            "alt+right",
            KeybindingScope::OutsideInputs,
            "navigate_forward",
            json!({}),
        ),
    ]
}

fn shortcut(chord: &str, action: &str, payload: Value) -> UiKeybinding {
    scoped_shortcut(
        &format!("{ID}.{action}"),
        chord,
        KeybindingScope::Global,
        action,
        payload,
    )
}

fn scoped_shortcut(
    id: &str,
    chord: &str,
    scope: KeybindingScope,
    action: &str,
    payload: Value,
) -> UiKeybinding {
    UiKeybinding {
        id: id.to_owned(),
        plugin_id: ID.to_owned(),
        chord: chord.to_owned(),
        scope,
        service: SERVICE.to_owned(),
        action_id: action.to_owned(),
        payload,
        priority: 0,
    }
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
        "get_state" => encode(&state::load(host).await?),
        "register_slot_provider" => {
            let item: SlotProvider = decode(input)?;
            extensions::put_record(host, NS_SLOT_PROVIDERS, &item.id, &item).await
        }
        "register_slot_surface" => {
            let item: SlotSurface = decode(input)?;
            extensions::put_record(host, NS_SLOT_SURFACES, &item.id, &item).await
        }
        "register_view" => {
            let item: ViewExtension = decode(input)?;
            extensions::put_record(host, NS_VIEWS, &item.id, &item).await
        }
        "register_settings_section" => {
            let item: SettingsSectionExtension = decode(input)?;
            extensions::put_record(host, NS_SETTINGS, &item.id, &item).await
        }
        "register_drawer_tab" => {
            let item: DrawerTabExtension = decode(input)?;
            extensions::put_record(host, NS_DRAWERS, &item.id, &item).await
        }
        "unregister_plugin" => extensions::unregister_plugin(host, decode(input)?).await,
        "list_extensions" => encode(&extensions::list_extensions(host).await?),
        "render_slot" => {
            let req: RenderSlotReq = decode(input)?;
            let nodes = extensions::render_slot(host, &req.slot).await?;
            encode(&RenderSlotRes { nodes })
        }
        _ => Err(unknown(service, method)),
    }
}

async fn ui_action<H: Host>(host: &H, request: UiActionReq) -> Result<Value, HostError> {
    let response = match request.action_id.as_str() {
        "toggle_focus" => toggle_focus(host).await?,
        "toggle_sidebar" => toggle_sidebar(host).await?,
        "set_view" => set_view(host, &request.payload).await?,
        "back" => back(host).await?,
        "navigate_back" => navigate_history(host, false).await?,
        "navigate_forward" => navigate_history(host, true).await?,
        "select_session" => select_session(host, &request.payload).await?,
        "toggle_panel" => toggle_panel(host).await?,
        "close_drawer" => close_drawer(host).await?,
        "dismiss_banner" => dismiss_banner(host).await?,
        "set_system_titlebar" => set_system_titlebar(host, &request.payload).await?,
        other => failed(format!("unsupported action {other}")),
    };
    encode(&response)
}

async fn toggle_focus<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    if studio.active_view != CHAT {
        return Ok(done(Value::Null));
    }
    let focus = !studio.focused();
    studio.preferences.insert("focus".into(), json!(focus));
    persist(host, &studio).await?;
    Ok(done(json!({ "focus": focus })))
}

async fn toggle_sidebar<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    if studio.focused() {
        studio.preferences.remove("focus");
        studio.sidebar_open = true;
    } else {
        studio.sidebar_open = !studio.sidebar_open;
    }
    persist(host, &studio).await?;
    Ok(done(json!({ "sidebar_open": studio.sidebar_open })))
}

async fn set_view<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(view) = state::payload_string(payload, "view") else {
        return Ok(failed("missing view".to_owned()));
    };
    if !is_valid_view(host, &view).await {
        return Ok(failed(format!("unknown view {view}")));
    }
    let mut studio = state::load(host).await?;
    let before = studio.clone();
    if studio.active_view != view {
        state::save_previous_view(host, Some(&studio.active_view)).await?;
    }
    if view == "settings"
        && let Some(tab) = state::payload_string(payload, "tab")
        && studio.settings_tab != tab
    {
        studio.settings_tab = tab;
        studio.status_banner = None;
    }
    studio.navigate(&view);
    history::record_transition(host, &before, &studio).await?;
    persist(host, &studio).await?;
    Ok(done(json!({ "active_view": view })))
}

async fn back<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    let before = studio.clone();
    let target = match state::load_previous_view(host).await? {
        Some(view) if view != studio.active_view && is_valid_view(host, &view).await => view,
        _ => CHAT.to_owned(),
    };
    studio.navigate(&target);
    studio.clear_view_state();
    state::save_previous_view(host, None).await?;
    history::record_transition(host, &before, &studio).await?;
    persist(host, &studio).await?;
    Ok(done(json!({ "active_view": target })))
}

async fn navigate_history<H: Host>(host: &H, forward: bool) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    let Some(entry) = history::step(host, &mut studio, forward).await? else {
        return Ok(done(json!({ "navigated": false })));
    };
    persist(host, &studio).await?;
    Ok(done(json!({
        "navigated": true,
        "active_view": entry.active_view,
        "session_id": entry.selected_session_id,
    })))
}

async fn select_session<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(id) = state::payload_string(payload, "session_id") else {
        return Ok(failed("missing session_id".to_owned()));
    };
    let mut studio = state::load(host).await?;
    let before = studio.clone();
    if studio.selected_session_id.as_ref() != Some(&id) {
        studio.selected_session_id = Some(id.clone());
        studio.clear_view_state();
    }
    studio.navigate(CHAT);
    state::save_previous_view(host, None).await?;
    history::record_transition(host, &before, &studio).await?;
    persist(host, &studio).await?;
    Ok(done(json!({ "session_id": id })))
}

async fn is_valid_view<H: Host>(host: &H, view: &str) -> bool {
    if BUILTIN_VIEWS.contains(&view) {
        return true;
    }
    extensions::list_extensions(host).await.is_ok_and(|ext| {
        ext.views
            .iter()
            .any(|item| item.id == view && !item.slot.trim().is_empty())
    })
}

async fn toggle_panel<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    let is_open = !studio.drawer.is_empty() && studio.drawer != CLOSED;
    studio.drawer = if is_open {
        CLOSED.to_owned()
    } else {
        CHANGES.to_owned()
    };
    studio.navigate(CHAT);
    persist(host, &studio).await?;
    Ok(done(json!({ "drawer": studio.drawer })))
}

async fn close_drawer<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    if studio.active_view != CHAT {
        return Ok(done(Value::Null));
    }
    if studio.focused() {
        studio.preferences.remove("focus");
    } else {
        studio.drawer = CLOSED.to_owned();
    }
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
    if !push_layout_patch(host, next).await {
        state::emit_updated(host).await?;
    }
    Ok(done(json!({ "use_system_titlebar": next })))
}

async fn push_layout_patch<H: Host>(host: &H, use_system_titlebar: bool) -> bool {
    let req = SetLayoutPatchReq {
        plugin_id: ID.to_owned(),
        priority: PRIORITY,
        patch: LayoutPatch {
            use_system_titlebar: Some(use_system_titlebar),
        },
    };
    call_void(host, services::UI, "set_layout_patch", &req)
        .await
        .is_ok()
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
