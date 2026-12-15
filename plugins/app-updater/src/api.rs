use nacho_contracts::app_update::{
    CheckUpdateReq, CheckUpdateRes, InstallUpdateReq, InstallUpdateRes,
};

use crate::{
    coordinator::{self, Mode},
    inventory, schedule,
};
use nacho_contracts::managed_updates::SetManagedUpdatePolicyReq;
use nacho_contracts::services;
use nacho_contracts::timer::CancelOwnerTimersReq;
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiNode, UiSlotUpdatedEvent, UiSurface};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{
    DEFAULT_FEED_URL, ID, SETTINGS_SECTION_ID, SETTINGS_SLOT, SIDEBAR_FOOTER_COMPACT_SLOT,
    SIDEBAR_FOOTER_SLOT, SIDEBAR_UPDATES_COMPACT_ID, SIDEBAR_UPDATES_ID, STATUS_BAR_SLOT,
    UI_SERVICE, UI_SHELL_SERVICE,
};
use crate::state::{self, UpdaterState};
use crate::{managed, ui};

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    let section = json!({
        "id": SETTINGS_SECTION_ID,
        "plugin_id": ID,
        "label": "Updates",
        "icon": "download",
        "slot": SETTINGS_SLOT,
        "order": 95
    });
    let _ = call_void(
        host,
        UI_SHELL_SERVICE,
        "register_settings_section",
        &section,
    )
    .await;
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
    *host.live().view() = crate::live::View {
        launch_revision: revision["revision"].as_str().map(str::to_owned),
        ..Default::default()
    };
    schedule::start(host).await;
    let env = state::fetch_env(host).await;
    let mounted = state::change(host, |st| {
        st.last_env = env;
        if st.available.as_ref().is_some_and(|upd| {
            st.last_env.as_ref().is_none_or(|env| {
                upd.version == env.current_version || upd.current_version != env.current_version
            })
        }) {
            st.available = None;
        }
    })
    .await;
    let inventory = if mounted.is_ok_and(|st| st.auto_update) {
        Some(managed::list(host, true, None).await)
    } else {
        None
    };
    *host
        .live()
        .launch_inventory
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = inventory;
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
        inventory::manual(host, &payload).await?;
        emit_updated(host).await;
        Ok(())
    } else {
        schedule::event(host, topic, payload).await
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
                schedule::components(host, count, owner).await?;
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
    let slot = input
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or(SETTINGS_SLOT);
    let mut st = state::load(host).await?;
    if slot == STATUS_BAR_SLOT {
        return Ok(Value::Null);
    }
    let live = host.live().view().clone();

    if matches!(slot, SIDEBAR_FOOTER_SLOT | SIDEBAR_FOOTER_COMPACT_SLOT) {
        let compact = slot == SIDEBAR_FOOTER_COMPACT_SLOT;
        let Some(root) = sidebar(&st, live.progress.as_deref(), compact) else {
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
    let entries = managed::list(host, true, None).await;
    let catalog = inventory::catalog(host, false).await.unwrap_or_default();
    let guard = if st.installable_update().is_some() {
        restart_guard(host).await
    } else {
        None
    };
    let setup = managed::setup_tab(host, &entries).await;
    let surface = UiSurface {
        id: "nacho.app-updater.settings".to_owned(),
        plugin_id: ID.to_owned(),
        service: UI_SERVICE.to_owned(),
        priority: 100,
        root: ui::render_settings_page(ui::Page {
            st: &st,
            entries: &entries,
            setup: setup.as_deref(),
            live: &live,
            catalog: &catalog,
            guard: guard.as_deref(),
        }),
    };
    encode(&surface)
}

fn sidebar(state: &UpdaterState, notice: Option<&str>, compact: bool) -> Option<UiNode> {
    if let Some(notice) = notice {
        return Some(ui::strip::progress(notice, compact));
    }
    if let Some(update) = state.visible_banner_update() {
        return Some(ui::strip::app(update, compact));
    }
    (state.installed > 0).then(|| ui::strip::summary(state.installed, compact))
}

async fn ui_action<H: Host>(host: &H, req: UiActionReq) -> Result<Value, HostError> {
    let res = match req.action_id.as_str() {
        "dismiss_update_notice" => {
            state::change(host, |st| st.installed = 0).await?;
            emit_updated(host).await;
            ok_res(None)
        }
        "update_plugin" => match coordinator::update_plugin(host, &req.payload).await {
            Ok(_) => ok_res(None),
            Err(err) => failed(err.message),
        },
        "managed_check" => managed::action(host, "check", &req.payload).await,
        "managed_apply" => managed::action(host, "apply", &req.payload).await,
        "check_updates" => action_check(host).await?,
        "install_update" => action_install(host, &req.payload).await?,
        "dismiss_banner" => action_dismiss(host, &req.payload).await?,
        "set_auto_update" => action_toggle_auto(host, &req.payload).await?,
        "save_config" => action_save_config(host, &req.payload).await?,
        "reset_feed" => action_reset_feed(host).await?,
        other => failed(format!("unsupported updater action: {other}")),
    };
    encode(&res)
}

async fn action_check<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    match coordinator::run(host, Mode::Check).await {
        Ok(_) => Ok(ok_res(None)),
        Err(err) => Ok(failed(err.message)),
    }
}

pub(crate) fn desktop_check_req(initial: &UpdaterState) -> CheckUpdateReq {
    CheckUpdateReq {
        endpoints: vec![initial.effective_feed_url()],
        pubkey: initial.effective_pubkey(),
        timeout_secs: Some(20),
    }
}

pub(crate) async fn check_desktop<H: Host>(
    host: &H,
    initial: &UpdaterState,
) -> Result<(), HostError> {
    let req = desktop_check_req(initial);
    let result =
        call_json::<_, _, CheckUpdateRes>(host, services::APP_UPDATE, "check_update", &req).await;
    apply_desktop_check(host, initial, result).await
}

pub(crate) async fn apply_desktop_check<H: Host>(
    host: &H,
    initial: &UpdaterState,
    result: Result<CheckUpdateRes, HostError>,
) -> Result<(), HostError> {
    let _lock = host.live().writes.lock().await;
    let mut st = state::load(host).await?;
    if st.feed_url != initial.feed_url || st.pubkey != initial.pubkey {
        return Err(HostError::new(
            "feed_changed",
            "Update settings changed. Check again.",
        ));
    }
    host.live().view().desktop_error = result
        .as_ref()
        .err()
        .map(|_| "Check failed. Try again.".into());
    let res = result?;
    st.last_env = Some(res.env);
    st.available = res.update;
    state::save(host, &st).await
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

async fn action_install<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let st = state::load(host).await?;
    if !st
        .installable_update()
        .is_some_and(|update| payload["version"] == update.version)
    {
        return Ok(failed(
            "This update is no longer available. Check again.".into(),
        ));
    }
    let Ok(guard) = host.live().start() else {
        return Ok(failed("Another update is in progress.".into()));
    };
    host.live().view().progress = Some("Updating desktop app…".into());
    emit_updated(host).await;
    if let Some(message) = restart_guard(host).await {
        drop(guard);
        emit_updated(host).await;
        return Ok(failed(message));
    }
    let req = InstallUpdateReq {
        endpoints: vec![st.effective_feed_url()],
        pubkey: st.effective_pubkey(),
        restart: true,
    };
    let result =
        call_json::<_, _, InstallUpdateRes>(host, services::APP_UPDATE, "install_update", &req)
            .await;
    drop(guard);
    let res = match result {
        Ok(res) => {
            host.live().view().desktop_error = None;
            state::change(host, |st| {
                st.available = None;
                st.record("Desktop app".into(), res.installed_version, false);
            })
            .await?;
            ok_res(Some(res.message))
        }
        Err(err) => {
            host.live().view().desktop_error = Some("Update failed. Try again.".into());
            failed(err.message)
        }
    };
    emit_updated(host).await;
    Ok(res)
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
    if let Some(key) = payload["key"].as_str()
        && let Some(entry) = remote_component(host, key).await
    {
        let enabled = checked.unwrap_or(!entry.item.remote_auto_update.unwrap_or(true));
        return toggle_remote_policy(host, &entry, enabled).await;
    }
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

async fn remote_component<H: Host>(host: &H, key: &str) -> Option<managed::Entry> {
    if !key.starts_with("component:") {
        return None;
    }
    let find = |entries: Vec<managed::Entry>| {
        entries
            .into_iter()
            .find(|entry| entry.key() == key && entry.item.remote_auto_update.is_some())
    };
    if let Some(entry) = find(managed::list(host, true, None).await) {
        return Some(entry);
    }
    find(managed::list(host, false, None).await)
}

async fn toggle_remote_policy<H: Host>(
    host: &H,
    entry: &managed::Entry,
    enabled: bool,
) -> Result<UiActionRes, HostError> {
    let request = SetManagedUpdatePolicyReq {
        id: entry.item.id.clone(),
        enabled,
    };
    if let Err(error) = host
        .call(&entry.service, "set_policy", encode(&request)?)
        .await
    {
        return Ok(failed(error.message));
    }
    if !enabled {
        host.live().view().deferred.remove(&entry.key());
    }
    let _ = managed::list(host, false, None).await;
    let _ = host.emit(topics::UI_UPDATED, json!({"kind":"updates"})).await;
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
