use std::sync::Mutex;

use nacho_contracts::services;
use nacho_contracts::ui::{
    KeybindingScope, LayoutPatch, RegisterKeybindingsReq, RegisterUiProviderReq, SetLayoutPatchReq,
    UiActionReq, UiActionRes, UiClientRequest, UiKeybinding, UiRenderReq,
};
use serde_json::{Value, json};

use crate::cache::SlotCache;
use crate::extensions::{
    self, DrawerTabExtension, NS_DRAWERS, NS_SETTINGS, NS_SLOT_PROVIDERS, NS_SLOT_SURFACES,
    NS_VIEWS, SettingsSectionExtension, SlotProvider, SlotSurface, ViewExtension,
};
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
        bindings: vec![
            shortcut("cmd+shift+f", "toggle_focus", json!({})),
            shortcut(
                "cmd+,",
                "set_view",
                json!({"view":"settings", "tab":"general"}),
            ),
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

fn shortcut(chord: &str, action: &str, payload: Value) -> UiKeybinding {
    UiKeybinding {
        id: format!("{ID}.{action}"),
        plugin_id: ID.to_owned(),
        chord: chord.to_owned(),
        scope: KeybindingScope::Global,
        service: SERVICE.to_owned(),
        action_id: action.to_owned(),
        payload,
        priority: 0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Invalidation {
    None,
    AllSlots,
    All,
}

pub(crate) struct DispatchOutcome {
    pub(crate) value: Value,
    pub(crate) invalidation: Invalidation,
}

fn structural(changed: bool) -> DispatchOutcome {
    DispatchOutcome {
        value: Value::Null,
        invalidation: if changed {
            Invalidation::All
        } else {
            Invalidation::None
        },
    }
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<DispatchOutcome, HostError> {
    if service != SERVICE {
        return Err(unknown(service, method));
    }
    match method {
        "render_ui" => {
            let req = decode::<Option<UiRenderReq>>(input)?.unwrap_or_default();
            Ok(read_only(encode(
                &render::window(host, &Mutex::new(SlotCache::new()), req).await?,
            )?))
        }
        "ui_action" => Ok(DispatchOutcome {
            value: ui_action(host, decode(input)?).await?,
            invalidation: Invalidation::AllSlots,
        }),
        "get_state" => Ok(read_only(encode(&state::load(host).await?)?)),
        "list_extensions" => Ok(read_only(encode(&extensions::list_extensions(host).await?)?)),
        "render_slot" => {
            let cache = Mutex::new(SlotCache::new());
            Ok(read_only(encode(
                &render::single_slot(host, &cache, decode(input)?).await?,
            )?))
        }
        _ => dispatch_extension(host, service, method, input).await,
    }
}

fn read_only(value: Value) -> DispatchOutcome {
    DispatchOutcome {
        value,
        invalidation: Invalidation::None,
    }
}

async fn dispatch_extension<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<DispatchOutcome, HostError> {
    let changed = match method {
        "register_slot_provider" => {
            let item: SlotProvider = decode(input)?;
            extensions::put_record(host, NS_SLOT_PROVIDERS, &item.id, &item).await?
        }
        "register_slot_surface" => {
            let item: SlotSurface = decode(input)?;
            extensions::put_record(host, NS_SLOT_SURFACES, &item.id, &item).await?
        }
        "register_view" => {
            let item: ViewExtension = decode(input)?;
            extensions::put_record(host, NS_VIEWS, &item.id, &item).await?
        }
        "register_settings_section" => {
            let item: SettingsSectionExtension = decode(input)?;
            extensions::put_record(host, NS_SETTINGS, &item.id, &item).await?
        }
        "register_drawer_tab" => {
            let item: DrawerTabExtension = decode(input)?;
            extensions::put_record(host, NS_DRAWERS, &item.id, &item).await?
        }
        "unregister_plugin" => extensions::unregister_plugin(host, decode(input)?).await?,
        _ => return Err(unknown(service, method)),
    };
    Ok(structural(changed))
}

async fn ui_action<H: Host>(
    host: &H,
    action: UiClientRequest<UiActionReq>,
) -> Result<Value, HostError> {
    let request = action.request;
    let response = match request.action_id.as_str() {
        "toggle_focus" => toggle_focus(host).await?,
        "toggle_sidebar" => toggle_sidebar(host).await?,
        "resize_sidebar" => resize_sidebar(host, &request.payload).await?,
        "set_view" => set_view(host, &request.payload).await?,
        "back" => crate::nav::back(host, &request.payload).await?,
        "forward" => crate::nav::step(host, true).await?,
        "exit_view" => crate::nav::exit_view(host, &request.payload).await?,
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

async fn resize_sidebar<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(width) = payload["width"].as_u64() else {
        return Ok(failed("invalid width".to_owned()));
    };
    let width = width.clamp(
        u64::from(state::MIN_RAIL_WIDTH),
        u64::from(state::MAX_RAIL_WIDTH),
    ) as u16;
    let mut studio = state::load(host).await?;
    if studio.sidebar_width != Some(width) {
        studio.sidebar_width = Some(width);
        persist(host, &studio).await?;
    }
    Ok(done(json!({ "width": width })))
}

async fn set_view<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(view) = state::payload_string(payload, "view") else {
        return Ok(failed("missing view".to_owned()));
    };
    if !is_valid_view(host, &view).await {
        return Ok(failed(format!("unknown view {view}")));
    }
    let mut studio = state::load(host).await?;
    let before = crate::nav::NavEntry::from(&studio);
    if view == "settings"
        && let Some(tab) = state::payload_string(payload, "tab")
        && studio.settings_tab != state::normalize_settings_tab(&tab)
    {
        studio.settings_tab = state::normalize_settings_tab(&tab).to_owned();
        studio.status_banner = None;
    }
    studio.navigate(&view);
    crate::nav::record_transition(host, before, &studio).await?;
    Ok(done(json!({ "active_view": view })))
}

async fn select_session<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(id) = state::payload_string(payload, "session_id") else {
        return Ok(failed("missing session_id".to_owned()));
    };
    let mut studio = state::load(host).await?;
    let before = crate::nav::NavEntry::from(&studio);
    if studio.selected_session_id.as_ref() != Some(&id) {
        studio.selected_session_id = Some(id.clone());
        studio.clear_view_state();
    }
    studio.navigate(CHAT);
    crate::nav::record_transition(host, before, &studio).await?;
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

pub(crate) fn done(data: Value) -> UiActionRes {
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
