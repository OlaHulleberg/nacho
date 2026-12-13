use nacho_contracts::app_update::{
    CheckUpdateReq, CheckUpdateRes, InstallUpdateReq, InstallUpdateRes,
};
use nacho_contracts::managed_updates::ManagedUpdateNotice;
use nacho_contracts::services;
#[cfg(feature = "native")]
use nacho_contracts::timer::CancelOwnerTimersReq;
use nacho_contracts::timer::ScheduleTimerReq;
use nacho_contracts::topics;
use nacho_contracts::ui::{UiActionReq, UiActionRes, UiNode, UiSlotUpdatedEvent, UiSurface};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{
    AUTO_CHECK_TOPIC, DEFAULT_FEED_URL, ID, SETTINGS_SECTION_ID, SETTINGS_SLOT,
    SIDEBAR_FOOTER_COMPACT_SLOT, SIDEBAR_FOOTER_SLOT, SIDEBAR_UPDATES_COMPACT_ID,
    SIDEBAR_UPDATES_ID, STATUS_BAR_SLOT, UI_SERVICE, UI_SHELL_SERVICE,
};
use crate::state::{self, UpdaterState};
use crate::{managed, ui};

const STARTUP_CHECK_DELAY_MS: u64 = 4_000;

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

    let mut st = state::load(host).await;
    st.last_env = state::fetch_env(host).await;
    if let Some(env) = &st.last_env {
        let should_schedule = st.auto_check && env.self_update_supported;
        if st.available.as_ref().is_some_and(|upd| {
            upd.version == env.current_version || upd.current_version != env.current_version
        }) {
            st.available = None;
            st.status_message = None;
        }

        if should_schedule {
            schedule_startup_check(host).await;
        }
    }
    let _ = state::save(host, &st).await;
    Ok(())
}

#[cfg(feature = "native")]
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

async fn schedule_startup_check<H: Host>(host: &H) {
    let req = ScheduleTimerReq {
        timer_id: Some("nacho.app-updater.startup".to_owned()),
        delay_ms: STARTUP_CHECK_DELAY_MS,
        topic: AUTO_CHECK_TOPIC.to_owned(),
        payload: json!({}),
        owner_plugin_id: ID.to_owned(),
    };
    let _ = call_void(host, services::TIMER, "schedule", &req).await;
}

pub(crate) async fn handle_event<H: Host>(host: &H, topic: &str) -> Result<(), HostError> {
    if topic == topics::UPDATES_CHANGED {
        emit_updated(host).await;
    } else if topic == AUTO_CHECK_TOPIC {
        let _ = run_check(host, true).await;
    }
    Ok(())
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
        "check_now" => encode(&run_check(host, false).await?),
        "get_state" => encode(&state::load(host).await),
        _ => Err(unknown(service, method)),
    }
}

async fn render_ui<H: Host>(host: &H, input: &Value) -> Result<Value, HostError> {
    let slot = input
        .get("slot")
        .and_then(Value::as_str)
        .unwrap_or(SETTINGS_SLOT);
    let mut st = state::load(host).await;
    if slot == STATUS_BAR_SLOT {
        return Ok(Value::Null);
    }
    let notice: Option<ManagedUpdateNotice> = call_json(
        host,
        services::PLUGIN_REPOS,
        "get_update_notice",
        &Value::Null,
    )
    .await
    .unwrap_or_default();
    if matches!(slot, SIDEBAR_FOOTER_SLOT | SIDEBAR_FOOTER_COMPACT_SLOT) {
        let compact = slot == SIDEBAR_FOOTER_COMPACT_SLOT;
        let Some(root) = sidebar(host, &st, notice.as_ref(), compact).await else {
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
    let entries = if notice.as_ref().is_some_and(|n| n.running) {
        Vec::new()
    } else {
        managed::list(host, false).await
    };
    let setup = managed::setup_tab(host, &entries).await;
    let surface = UiSurface {
        id: "nacho.app-updater.settings".to_owned(),
        plugin_id: ID.to_owned(),
        service: UI_SERVICE.to_owned(),
        priority: 100,
        root: ui::render_settings_page(&st, &entries, setup.as_deref(), notice.as_ref()),
    };
    encode(&surface)
}

async fn sidebar<H: Host>(
    host: &H,
    state: &UpdaterState,
    notice: Option<&ManagedUpdateNotice>,
    compact: bool,
) -> Option<UiNode> {
    if let Some(notice) = notice {
        let studio = host
            .call(UI_SHELL_SERVICE, "get_state", Value::Null)
            .await
            .unwrap_or_default();
        let on_updates =
            studio["active_view"] == "settings" && studio["settings_tab"] == SETTINGS_SECTION_ID;
        let on_progress_page = notice.running && studio["active_view"] == "plugins";
        if !on_updates && !on_progress_page {
            return Some(ui::strip::notice(notice, compact));
        }
    }
    if let Some(update) = state.visible_banner_update() {
        return Some(ui::strip::app(update, compact));
    }
    if notice.is_some_and(|notice| notice.running) {
        return None;
    }
    ui::managed::sidebar(&managed::list(host, true).await, compact)
}

async fn ui_action<H: Host>(host: &H, req: UiActionReq) -> Result<Value, HostError> {
    let res = match req.action_id.as_str() {
        "dismiss_update_notice" => {
            call_void(
                host,
                services::PLUGIN_REPOS,
                "dismiss_update_notice",
                &Value::Null,
            )
            .await?;
            ok_res(None)
        }
        "managed_check" => managed::action(host, "check", &req.payload).await,
        "managed_apply" => managed::action(host, "apply", &req.payload).await,
        "check_updates" => action_check(host).await?,
        "install_update" => action_install(host, &req.payload).await?,
        "dismiss_banner" => action_dismiss(host, &req.payload).await?,
        "toggle_auto_check" => action_toggle_auto(host).await?,
        "save_config" => action_save_config(host, &req.payload).await?,
        "reset_feed" => action_reset_feed(host).await?,
        other => failed(format!("unsupported updater action: {other}")),
    };
    encode(&res)
}

async fn action_check<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    match run_check(host, false).await {
        Ok(st) => Ok(UiActionRes {
            ok: true,
            message: st.status_message,
            data: Value::Null,
        }),
        Err(err) => Ok(failed(err.message)),
    }
}

async fn run_check<H: Host>(host: &H, silent: bool) -> Result<UpdaterState, HostError> {
    let initial = state::load(host).await;
    let req = CheckUpdateReq {
        endpoints: vec![initial.effective_feed_url()],
        pubkey: initial.effective_pubkey(),
        timeout_secs: Some(20),
    };
    let result =
        call_json::<_, _, CheckUpdateRes>(host, services::APP_UPDATE, "check_update", &req).await;
    let mut st = state::load(host).await;
    if st.feed_url != initial.feed_url || st.pubkey != initial.pubkey {
        return Err(HostError::new(
            "feed_changed",
            "Update settings changed. Check again.",
        ));
    }
    match result {
        Ok(res) => {
            st.last_env = Some(res.env);
            st.last_error = None;
            st.status_message = Some(match &res.update {
                Some(upd) => format!("Nacho v{} is available.", upd.version),
                None => "You're running the latest version.".to_owned(),
            });
            st.available = res.update;
            state::save(host, &st).await?;
            emit_updated(host).await;
            Ok(st)
        }
        Err(err) => {
            if !silent {
                st.last_error = Some(err.message.clone());
                st.status_message = None;
                let _ = state::save(host, &st).await;
                emit_updated(host).await;
            }
            Err(err)
        }
    }
}

async fn action_install<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let st = state::load(host).await;
    if !st
        .installable_update()
        .is_some_and(|update| payload["version"] == update.version)
    {
        return Ok(failed(
            "This update is no longer available. Check again.".into(),
        ));
    }
    let req = InstallUpdateReq {
        endpoints: vec![st.effective_feed_url()],
        pubkey: st.effective_pubkey(),
        restart: true,
    };
    let result =
        call_json::<_, _, InstallUpdateRes>(host, services::APP_UPDATE, "install_update", &req)
            .await;
    let mut st = state::load(host).await;
    match result {
        Ok(res) => {
            st.last_error = None;
            st.status_message = Some(res.message.clone());
            st.available = None;
            let _ = state::save(host, &st).await;
            emit_updated(host).await;
            Ok(UiActionRes {
                ok: true,
                message: Some(res.message),
                data: Value::Null,
            })
        }
        Err(err) => {
            st.last_error = Some(err.message.clone());
            st.status_message = None;
            let _ = state::save(host, &st).await;
            emit_updated(host).await;
            Ok(failed(err.message))
        }
    }
}

async fn action_dismiss<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let mut st = state::load(host).await;
    if let Some(upd) = &st.available
        && (payload.is_null() || payload["version"] == upd.version)
    {
        st.dismissed_version = Some(upd.version.clone());
        state::save(host, &st).await?;
        emit_updated(host).await;
    }
    Ok(ok_res(None))
}

async fn action_toggle_auto<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut st = state::load(host).await;
    st.auto_check = !st.auto_check;
    state::save(host, &st).await?;
    emit_updated(host).await;
    Ok(ok_res(None))
}

async fn action_save_config<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let mut st = state::load(host).await;
    let previous = (st.effective_feed_url(), st.effective_pubkey());
    if let Some(feed) = read_field(payload, "app_updater_feed_url") {
        let trimmed = feed.trim();
        st.feed_url = if trimmed.is_empty() {
            DEFAULT_FEED_URL.to_owned()
        } else {
            trimmed.to_owned()
        };
    }
    if let Some(pubkey) = read_field(payload, "app_updater_pubkey") {
        st.pubkey = pubkey.trim().to_owned();
    }
    if previous != (st.effective_feed_url(), st.effective_pubkey()) {
        st.available = None;
    }
    st.last_error = None;
    st.status_message = Some("Update feed settings saved.".to_owned());
    state::save(host, &st).await?;
    emit_updated(host).await;
    Ok(ok_res(st.status_message))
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
    let mut st = state::load(host).await;
    if st.effective_feed_url() != DEFAULT_FEED_URL {
        st.available = None;
    }
    st.feed_url = DEFAULT_FEED_URL.to_owned();
    st.last_error = None;
    st.status_message = Some("Reset update feed to default.".to_owned());
    state::save(host, &st).await?;
    emit_updated(host).await;
    Ok(ok_res(st.status_message))
}

async fn emit_updated<H: Host>(host: &H) {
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
    let _ = host.emit(topics::UI_UPDATED, json!({})).await;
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
