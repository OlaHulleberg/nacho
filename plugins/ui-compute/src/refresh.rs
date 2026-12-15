use nacho_contracts::{services, topics};
use serde_json::{Value, json};

use crate::host::Host;
use crate::manifest::{NAMESPACE, SETTINGS_SECTION_ID, UI_SHELL_SERVICE};
use crate::{model, state, store};

const LAST_SYNC: &str = "last_acp_sync_ms";
const AUTH_STALE_MS: u64 = 600_000;
const VERSION_STALE_MS: u64 = 3_600_000;
const AUTO_SYNC_COOLDOWN_MS: u64 = 60_000;

pub(crate) async fn on_event<H: Host>(host: &H, topic: &str, data: &Value) {
    if topic != topics::UI_UPDATED
        || !matches!(
            data["kind"].as_str(),
            Some("state" | "ui_compute" | "runtimes" | "sandboxes" | "acp_remote")
        )
    {
        return;
    }
    let Ok(studio) = host.call(UI_SHELL_SERVICE, "get_state", Value::Null).await else {
        return;
    };
    if studio["active_view"] != "settings" || studio["settings_tab"] != SETTINGS_SECTION_ID {
        return;
    }
    let now = state::now_epoch_ms();
    if let Ok(Some(last)) = store::get::<u64, _>(host, NAMESPACE, LAST_SYNC).await
        && last > 0
        && now.saturating_sub(last) < AUTO_SYNC_COOLDOWN_MS
    {
        return;
    }
    let ui_state = state::load(host).await;
    let view = model::load_cached(host, ui_state.host_check.as_ref()).await;
    if view.active_host_ready()
        && let Some(acp) = &view.acp
        && has_stale_acp_status(&view, acp, now)
    {
        let _ = store::put(host, NAMESPACE, LAST_SYNC, &now).await;
        let _ = host
            .call(
                services::ACP_REMOTE,
                "sync_stale_status",
                json!({ "defer": true }),
            )
            .await;
    }
}

fn has_stale_acp_status(
    view: &model::ComputeView,
    acp: &nacho_contracts::acp_remote::ListAcpRemoteRes,
    now_ms: u64,
) -> bool {
    acp.harnesses.iter().filter(|h| h.enabled).any(|h| {
        let auth_stale = h.auth.is_some()
            && is_ts_stale(
                view.auth_for(&h.id).and_then(|st| st.checked_at_ms),
                now_ms,
                AUTH_STALE_MS,
            );
        let ver_stale = h.update.is_some()
            && is_ts_stale(
                view.version_for(&h.id).and_then(|st| st.checked_at_ms),
                now_ms,
                VERSION_STALE_MS,
            );
        auth_stale || ver_stale
    })
}

fn is_ts_stale(checked_at_ms: Option<u64>, now_ms: u64, ttl_ms: u64) -> bool {
    let Some(checked) = checked_at_ms else {
        return true;
    };
    now_ms.saturating_sub(checked) >= ttl_ms
}
