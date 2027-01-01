use nacho_contracts::app_update::{
    CheckUpdateReq, CheckUpdateRes, InstallUpdateReq, InstallUpdateRes,
};

use crate::{
    coordinator::{self, Mode},
    inventory, schedule,
};
use nacho_contracts::services;
use nacho_contracts::timer::CancelOwnerTimersReq;
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiNode, UiSlotUpdatedEvent, UiSurface};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{
    ADVANCED_SLOT, DEFAULT_FEED_URL, ID, SETTINGS_SLOT, SIDEBAR_FOOTER_COMPACT_SLOT,
    SIDEBAR_FOOTER_SLOT, SIDEBAR_UPDATES_COMPACT_ID, SIDEBAR_UPDATES_ID, STATUS_BAR_SLOT,
    UI_SERVICE, UI_SHELL_SERVICE,
};
use crate::state::{self, UpdaterState};
use crate::{managed, ui};

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    register_slot(host, "nacho.app-updater.advanced", ADVANCED_SLOT, 100).await;
    register_slot(host, "nacho.app-updater.settings", SETTINGS_SLOT, 100).await;
    register_slot(host, SIDEBAR_UPDATES_ID, SIDEBAR_FOOTER_SLOT, 10).await;
    register_slot(
        host,
        SIDEBAR_UPDATES_COMPACT_ID,
        SIDEBAR_FOOTER_COMPACT_SLOT,
        10,
    )
    .await;

    let revision = inventory::operations(host).await;
    host.live()
        .set_launch_revision(revision["revision"].as_str().map(str::to_owned));
    schedule::start(host).await;
    let env = state::fetch_env(host).await;
    let auto_update = match state::load(host).await {
        Ok(mut st) => {
            let before = st.clone();
            st.last_env = env;
            if st.available.as_ref().is_some_and(|upd| {
                st.last_env.as_ref().is_none_or(|env| {
                    upd.version == env.current_version || upd.current_version != env.current_version
                })
            }) {
                st.available = None;
            }
            if st != before {
                let _ = state::save(host, &st).await;
            }
            st.auto_update
        }
        Err(_) => false,
    };
    let inventory = if auto_update {
        Some(managed::list(host, true, None).await)
    } else {
        None
    };
    host.live().set_launch(inventory);
    Ok(())
}

pub(crate) async fn unmount<H: Host>(host: &H) -> Result<(), HostError> {
    let _ = call_void(
        host,
        services::TIMER,
        "cancel_owner",
        &CancelOwnerTimersReq {
            owner_plugin_id: ID.to_owned(),
        },
    )
    .await;
    let _ = call_void(
        host,
        UI_SHELL_SERVICE,
        "unregister_plugin",
        &json!({ "plugin_id": ID }),
    )
    .await;
    Ok(())
}

async fn register_slot<H: Host>(host: &H, id: &str, slot: &str, priority: i32) {
    let req = json!({
        "id": id,
        "plugin_id": ID,
        "service": UI_SERVICE,
        "slot": slot,
        "priority": priority,
        "scoped_invalidation": true
    });
    let _ = call_void(host, UI_SHELL_SERVICE, "register_slot_provider", &req).await;
}

pub(crate) async fn handle_event<H: Host>(
    host: &H,
    topic: &str,
    payload: Value,
) -> Result<(), HostError> {
    if topic == topics::UPDATES_CHANGED {
        if let Some(message) = payload["app_update_progress"].as_str() {
            let mut view = host.live().view();
            if view.desktop_updating {
                view.progress = Some(message.into());
            }
        }
        inventory::manual(host, &payload).await?;
        if payload["pool_changed"] == true {
            schedule::wake_retry(host, 350).await;
        }
        emit_updated(host).await;
        Ok(())
    } else {
        schedule::event(host, topic).await
    }
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != UI_SERVICE {
        return Err(unknown(service, method));
    }
    match method {
        "render_ui" => render_ui(host, &input).await,
        "ui_action" => ui_action(host, decode(input)?).await,
        "check_now" => coordinator::run(host, Mode::Check).await,
        "progress" => encode(&host.live().view().progress),
        "update_components" => {
            let count = input["count"].as_u64().unwrap_or_default() as usize;
            let owner = input["owner"].as_str().map(str::to_owned);
            if input["background"] == true {
                coordinator::enqueue(host, Mode::Components(count, owner)).await?;
                Ok(Value::Null)
            } else {
                coordinator::run(host, Mode::Components(count, owner)).await
            }
        }
        "get_state" => encode(&state::load(host).await?),
        _ => Err(unknown(service, method)),
    }
}

async fn render_ui<H: Host>(host: &H, input: &Value) -> Result<Value, HostError> {
    let slot = input["request"]["slot"]
        .as_str()
        .or_else(|| input["slot"].as_str())
        .unwrap_or(SETTINGS_SLOT);
    let mut st = state::load(host).await?;
    if slot == STATUS_BAR_SLOT {
        return Ok(Value::Null);
    }
    let live = host.live().view().clone();

    if matches!(slot, SIDEBAR_FOOTER_SLOT | SIDEBAR_FOOTER_COMPACT_SLOT) {
        let compact = slot == SIDEBAR_FOOTER_COMPACT_SLOT;
        let Some(root) = sidebar(&st, &live, live.progress.as_deref(), compact) else {
            return Ok(Value::Null);
        };
        return encode(&UiSurface {
            id: if compact {
                SIDEBAR_UPDATES_COMPACT_ID
            } else {
                SIDEBAR_UPDATES_ID
            }
            .into(),
            plugin_id: ID.into(),
            service: UI_SERVICE.into(),
            priority: 10,
            root,
        });
    }
    if st.last_env.is_none() {
        st.last_env = state::fetch_env(host).await;
    }
    if slot == ADVANCED_SLOT {
        return render_advanced(&st, input);
    }
    let catalog = inventory::catalog(host, false).await.unwrap_or_default();
    let components = managed::list(host, true, None).await;
    let guard = if !st.is_android() && st.installable_update().is_some() {
        restart_guard(host).await
    } else {
        None
    };
    let surface = UiSurface {
        id: "nacho.app-updater.settings".to_owned(),
        plugin_id: ID.to_owned(),
        service: UI_SERVICE.to_owned(),
        priority: 100,
        root: ui::render_settings_page(ui::Page {
            st: &st,
            live: &live,
            catalog: &catalog,
            components: &components,
            guard: guard.as_deref(),
        }),
    };
    encode(&surface)
}

fn render_advanced(st: &UpdaterState, input: &Value) -> Result<Value, HostError> {
    if st.is_android() || input["client_context"]["form_factor"] == "mobile" {
        return Ok(Value::Null);
    }
    encode(&UiSurface {
        id: "nacho.app-updater.advanced".into(),
        plugin_id: ID.into(),
        service: UI_SERVICE.into(),
        priority: 100,
        root: ui::render_config_card(st),
    })
}

fn sidebar(
    state: &UpdaterState,
    live: &crate::live::View,
    notice: Option<&str>,
    compact: bool,
) -> Option<UiNode> {
    if live.desktop_updating {
        return Some(ui::strip::progress(
            notice.unwrap_or("Updating desktop app…"),
            compact,
        ));
    }
    state.visible_banner_update().map(|update| {
        if live.desktop_queued(&update.version) {
            ui::strip::progress(
                if state.is_android() {
                    "Android update queued"
                } else {
                    "Desktop update queued"
                },
                compact,
            )
        } else {
            ui::strip::app(update, compact, state.is_android())
        }
    })
}

async fn ui_action<H: Host>(host: &H, req: UiActionReq) -> Result<Value, HostError> {
    let field = |name: &str| req.payload[name].as_str().unwrap_or_default().to_owned();
    let res = match req.action_id.as_str() {
        "dismiss_update_notice" => {
            state::change(host, |st| st.installed = 0).await?;
            emit_updated(host).await;
            ok_res(None)
        }
        "update_plugin" => update_action(host, Mode::Plugin(field("id"))).await,
        "check_updates" => update_action(host, Mode::Check).await,
        "retry_runtime" => update_action(host, Mode::RetryRuntime(field("key"))).await,
        "force_pause_update" | "cancel_update" => {
            pause_control(host, &field("key"), &req.action_id).await
        }
        "apply_component" => update_action(host, Mode::ApplyComponent(field("key"))).await,
        "install_update" => update_action(host, Mode::Install(field("version"))).await,
        "dismiss_banner" => action_dismiss(host, &req.payload).await?,
        "set_auto_update" => action_toggle_auto(host, &req.payload).await?,
        "save_config" => action_save_config(host, &req.payload).await?,
        "reset_feed" => action_reset_feed(host).await?,
        other => failed(format!("unsupported updater action: {other}")),
    };
    encode(&res)
}

async fn update_action<H: Host>(host: &H, mode: Mode) -> UiActionRes {
    let checking = mode == Mode::Check;
    match coordinator::run(host, mode).await {
        Err(err) if err.code == "inline_install" => UiActionRes {
            ok: false,
            message: None,
            data: Value::Null,
        },
        Err(_) if checking && host.live().view().desktop_error.is_some() => ok_res(None),
        Ok(Value::String(message)) => ok_res(Some(message)),
        Ok(_) => ok_res(None),
        Err(err) => failed(err.message),
    }
}

pub(crate) fn desktop_check_req(initial: &UpdaterState, background: bool) -> CheckUpdateReq {
    CheckUpdateReq {
        endpoints: vec![initial.effective_feed_url()],
        pubkey: initial.effective_pubkey(),
        timeout_secs: Some(if background { 8 } else { 20 }),
        background,
    }
}

pub(crate) async fn check_desktop<H: Host>(
    host: &H,
    initial: &UpdaterState,
    background: bool,
) -> Result<(), HostError> {
    let req = desktop_check_req(initial, background);
    let result =
        call_json::<_, _, CheckUpdateRes>(host, services::APP_UPDATE, "check_update", &req).await;
    apply_desktop_check(host, initial, result).await
}

pub(crate) async fn apply_desktop_check<H: Host>(
    host: &H,
    initial: &UpdaterState,
    result: Result<CheckUpdateRes, HostError>,
) -> Result<(), HostError> {
    let _lock = host.live().write().await?;
    let mut st = state::load(host).await?;
    if st.feed_url != initial.feed_url || st.pubkey != initial.pubkey {
        return Err(HostError::new(
            "feed_changed",
            "Update settings changed. Check again.",
        ));
    }
    host.live().view().desktop_notice = None;
    host.live().view().desktop_error = result
        .as_ref()
        .err()
        .map(|err| safe_message(err, "Check failed. Try again."));
    let res = result?;
    st.last_env = Some(res.env);
    st.available = res.update;
    state::save(host, &st).await
}

fn safe_message(err: &HostError, fallback: &str) -> String {
    let text = err.message.trim();
    if text.is_empty()
        || text.len() > 300
        || text.contains("://")
        || text.contains(char::is_control)
    {
        fallback.into()
    } else {
        text.into()
    }
}

async fn restart_guard<H: Host>(host: &H) -> Option<String> {
    let status = host
        .call(services::KERNEL_CONTROL, "status", Value::Null)
        .await
        .unwrap_or_default();
    let count = status["active_work_count"].as_u64();
    match count {
        Some(0) if status["is_idle"] == true => None,
        Some(n) if n > 0 => Some(format!(
            "Waiting for {n} active turn{} to finish before restarting.",
            if n == 1 { "" } else { "s" }
        )),
        _ => Some("Waiting for the app to confirm it’s idle before restarting.".into()),
    }
}

pub(crate) async fn install<H: Host>(host: &H, version: &str) -> Result<Value, HostError> {
    let st = state::load(host).await?;
    if !st
        .installable_update()
        .is_some_and(|update| version == update.version)
    {
        return Err(HostError::new(
            "stale",
            "This update is no longer available. Check again.",
        ));
    }
    {
        let mut view = host.live().view();
        view.reset_app_feedback();
        view.progress = Some(format!("Updating {}…", st.app_label()));
        view.desktop_updating = true;
    }
    emit_updated(host).await;
    if !st.is_android()
        && let Some(message) = restart_guard(host).await
    {
        return Err(HostError::new("restart_blocked", message));
    }
    let req = InstallUpdateReq {
        endpoints: vec![st.effective_feed_url()],
        pubkey: st.effective_pubkey(),
        restart: !st.is_android(),
    };
    let result =
        call_json::<_, _, InstallUpdateRes>(host, services::APP_UPDATE, "install_update", &req)
            .await;
    match result {
        Ok(res) => {
            host.live().view().desktop_error = None;
            state::change(host, |st| {
                st.available = None;
                st.record(st.app_label().into(), res.installed_version, false);
            })
            .await?;
            Ok(Value::String(res.message))
        }
        Err(err) => {
            let mut view = host.live().view();
            if err.code == "permission_required" {
                view.desktop_notice = Some(err.message);
            } else {
                view.desktop_error = Some(safe_message(&err, "Update failed. Try again."));
            }
            Err(HostError::new("inline_install", ""))
        }
    }
}

async fn action_dismiss<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    state::change(host, |st| {
        if let Some(upd) = &st.available
            && (payload.is_null() || payload["version"] == upd.version)
        {
            st.dismissed_version = Some(upd.version.clone());
        }
    })
    .await?;
    emit_updated(host).await;
    Ok(ok_res(None))
}

async fn action_toggle_auto<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let checked = payload["checked"].as_bool();
    let policy = state::change(host, |st| {
        if let Some(key) = payload["key"].as_str() {
            if checked.unwrap_or_else(|| st.held.contains(key)) {
                st.held.remove(key);
            } else {
                st.held.insert(key.into());
            }
        } else {
            st.auto_update = checked.unwrap_or(!st.auto_update);
        }
    })
    .await?;
    host.live().view().deferred.retain(|key| policy.allows(key));
    emit_updated(host).await;
    Ok(ok_res(None))
}

async fn action_save_config<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    state::change(host, |st| {
        let previous = (st.effective_feed_url(), st.effective_pubkey());
        if let Some(feed) = read_field(payload, "app_updater_feed_url") {
            st.feed_url = feed.trim().into();
        }
        if let Some(pubkey) = read_field(payload, "app_updater_pubkey") {
            st.pubkey = pubkey.trim().into();
        }
        if previous != (st.effective_feed_url(), st.effective_pubkey()) {
            st.available = None;
        }
    })
    .await?;
    host.live().view().desktop_error = None;
    emit_updated(host).await;
    Ok(ok_res(Some("Update feed settings saved.".into())))
}

fn read_field<'a>(payload: &'a Value, field_id: &str) -> Option<&'a str> {
    if let Some(val) = payload
        .get("fields")
        .and_then(|fields| fields.get(field_id))
        .and_then(Value::as_str)
    {
        return Some(val);
    }
    if let Some(val) = payload.get(field_id).and_then(Value::as_str) {
        return Some(val);
    }
    if payload.get("field_id").and_then(Value::as_str) == Some(field_id) {
        return payload
            .get("value")
            .or_else(|| payload.get("text"))
            .and_then(Value::as_str);
    }
    None
}

async fn action_reset_feed<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    action_save_config(host, &json!({"app_updater_feed_url":DEFAULT_FEED_URL})).await
}

pub(crate) async fn emit_updated<H: Host>(host: &H) {
    for slot in [
        SETTINGS_SLOT,
        ADVANCED_SLOT,
        SIDEBAR_FOOTER_SLOT,
        SIDEBAR_FOOTER_COMPACT_SLOT,
    ] {
        let event = UiSlotUpdatedEvent {
            plugin_id: Some(ID.to_owned()),
            surface_id: None,
            slot_id: Some(slot.to_owned()),
            session_id: None,
            kind: None,
        };
        if let Ok(payload) = encode(&event) {
            let _ = host.emit(topics::UI_SLOT_UPDATED, payload).await;
        }
    }
}

fn ok_res(message: Option<String>) -> UiActionRes {
    UiActionRes {
        ok: true,
        message,
        data: Value::Null,
    }
}

pub(crate) fn failed(message: String) -> UiActionRes {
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

async fn pause_control<H: Host>(host: &H, key: &str, method: &str) -> UiActionRes {
    let entries = crate::managed::list(host, true, None).await;
    let Some(entry) = entries.iter().find(|e| e.key() == key) else {
        return failed("Update no longer available".into());
    };
    let result = crate::managed::request(host, entry, method, false).await;
    emit_updated(host).await;
    match result {
        Ok(_) => ok_res(None),
        Err(e) => failed(e),
    }
}
