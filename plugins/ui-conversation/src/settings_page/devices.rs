mod panel;

use super::*;
use crate::events::subagents::now_ms;
use crate::host::encode;
use nacho_contracts::accounts::{AccountProvider, AccountScope, AccountStatus, ListAccountsRes};
use nacho_contracts::storage::{KvComparePutReq, KvGetReq, KvGetRes, KvMutation, KvPutReq};
use nacho_contracts::ui::UiFormFactor;
use serde::Serialize;

const KEY: &str = "device_list";
const TTL_MS: u64 = 60_000;
const UNAVAILABLE: &str = "Device management is unavailable. Check your workspace connection.";
const STALE: &str = "This device list has changed. Refresh and try again.";

#[derive(Deserialize, Serialize)]
struct Device {
    device_id: String,
    name: String,
    current: bool,
    created_at_ms: Option<u64>,
    last_seen_ms: Option<u64>,
    revoked_at_ms: Option<u64>,
}

#[derive(Deserialize, Serialize)]
struct Devices {
    current_device_id: String,
    devices: Vec<Device>,
}

impl Devices {
    fn valid(&self) -> bool {
        let mut ids = std::collections::HashSet::new();
        self.devices.iter().all(|d| {
            !d.device_id.is_empty()
                && d.device_id.len() <= 128
                && d.device_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                && ids.insert(&d.device_id)
                && d.current == (d.device_id == self.current_device_id)
        }) && self
            .devices
            .iter()
            .any(|d| d.current && d.revoked_at_ms.is_none())
    }

    fn other(&self, id: &str) -> bool {
        self.devices
            .iter()
            .any(|d| d.device_id == id && !d.current && d.revoked_at_ms.is_none())
    }
}

#[derive(Deserialize, Serialize)]
struct View {
    account: AccountProvider,
    fetched_at: u64,
    list: Option<Devices>,
    pending: Option<String>,
}

impl View {
    async fn fetch(host: &impl Host, account: AccountProvider) -> Self {
        let list = call_json::<_, _, Devices>(host, &account.service, "list_devices", &json!({}))
            .await
            .ok()
            .filter(Devices::valid);
        Self {
            account,
            fetched_at: now_ms(),
            list,
            pending: None,
        }
    }

    fn fresh(&self, account: &AccountProvider) -> bool {
        self.account == *account
            && now_ms()
                .checked_sub(self.fetched_at)
                .is_some_and(|age| age < TTL_MS)
    }

    async fn store(&self, host: &impl Host, expected: Option<Value>) -> Result<bool, HostError> {
        let write = KvPutReq {
            namespace: crate::state::NAMESPACE.into(),
            key: KEY.into(),
            value: encode(self)?,
        };
        let mutation = KvMutation::ephemeral(KvComparePutReq { write, expected });
        call_json(host, services::STORAGE, "kv_compare_put", &mutation).await
    }
}

async fn cached(host: &impl Host) -> Result<Option<Value>, HostError> {
    let request = KvGetReq {
        namespace: crate::state::NAMESPACE.into(),
        key: KEY.into(),
    };
    let result: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    Ok(result.value)
}

fn matching(value: &Option<Value>, account: &AccountProvider) -> Option<View> {
    let view: View = serde_json::from_value(value.clone()?).ok()?;
    view.fresh(account).then_some(view)
}

async fn workspace(host: &impl Host) -> Result<AccountProvider, &'static str> {
    let accounts: ListAccountsRes = call_json(host, services::ACCOUNTS, "list", &Value::Null)
        .await
        .map_err(|_| UNAVAILABLE)?;
    let account = accounts
        .accounts
        .into_iter()
        .find(|p| {
            p.scope == AccountScope::Workspace
                && p.status == AccountStatus::SignedIn
                && accounts.primary_id.as_ref().is_none_or(|id| id == &p.id)
        })
        .ok_or("Sign in to your workspace to manage devices.")?;
    let extensions = host
        .call("service.ui.shell", "list_extensions", Value::Null)
        .await
        .map_err(|_| UNAVAILABLE)?;
    let supported = extensions["slot_providers"]
        .as_array()
        .is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry["slot"] == "onboarding:entry"
                    && entry["service"] == account.service
                    && entry["plugin_id"] == account.plugin_id
                    && entry["metadata"]["runtime_id"] == account.id
                    && entry["metadata"]["capabilities"]
                        .as_array()
                        .is_some_and(|caps| caps.iter().any(|cap| cap == "device_pairing"))
            })
        });
    supported.then_some(account).ok_or(UNAVAILABLE)
}

fn desktop(client: Option<&UiClientContext>) -> bool {
    client.is_some_and(|c| c.form_factor == UiFormFactor::Desktop)
}

pub(super) async fn section(host: &impl Host, client: Option<&UiClientContext>) -> UiNode {
    if !desktop(client) {
        return nodes::boxed(
            settings_group_style(),
            vec![identity_row(
                "smartphone",
                "This device",
                "Current session · Manage paired devices on your desktop.",
                None,
            )],
        );
    }
    let account = match workspace(host).await {
        Ok(account) => account,
        Err(message) => return panel::unavailable(message),
    };
    let Ok(value) = cached(host).await else {
        return panel::unavailable(UNAVAILABLE);
    };
    let capability = KvGetReq {
        namespace: "ui_client".into(),
        key: "capabilities".into(),
    };
    let can_show = call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &capability)
        .await
        .ok()
        .and_then(|r| r.value)
        .is_some_and(|v| v["ephemeral_image"] == true);
    if let Some(view) = matching(&value, &account) {
        return panel::render(&view, can_show);
    }
    let view = View::fetch(host, account).await;
    if !view.store(host, value).await.unwrap_or(false) {
        return panel::unavailable(STALE);
    }
    panel::render(&view, can_show)
}

pub(super) async fn apply(
    host: &impl Host,
    request: UiActionReq,
    client: Option<&UiClientContext>,
) -> Result<UiActionRes, HostError> {
    let studio = crate::state::load(host).await?;
    if !desktop(client)
        || studio.active_view != "settings"
        || !matches!(studio.settings_tab.as_str(), "account" | "devices")
    {
        return Ok(crate::api::failed(STALE.into()));
    }
    let Ok(account) = workspace(host).await else {
        return Ok(crate::api::failed(UNAVAILABLE.into()));
    };
    let expected = cached(host).await?;
    if request.action_id == "refresh_devices" {
        let view = View::fetch(host, account).await;
        return save(host, &view, expected, None).await;
    }
    let Some(mut view) = matching(&expected, &account) else {
        return Ok(crate::api::failed(STALE.into()));
    };
    let id = request.payload["device_id"].as_str().unwrap_or_default();
    if !view.list.as_ref().is_some_and(|list| {
        request.payload["current_device_id"] == list.current_device_id && list.other(id)
    }) {
        return Ok(crate::api::failed(STALE.into()));
    }
    match request.action_id.as_str() {
        "request_device_revoke" => view.pending = Some(id.into()),
        "cancel_device_revoke" if view.pending.as_deref() == Some(id) => view.pending = None,
        "confirm_device_revoke" if view.pending.as_deref() == Some(id) => {
            view.pending = None;
            if view.store(host, expected).await? {
                return revoke(host, view, id).await;
            }
            return Ok(crate::api::failed(STALE.into()));
        }
        _ => return Ok(crate::api::failed(STALE.into())),
    }
    save(host, &view, expected, None).await
}

async fn revoke(host: &impl Host, view: View, id: &str) -> Result<UiActionRes, HostError> {
    let Some(list) = &view.list else {
        return Ok(crate::api::failed(STALE.into()));
    };
    let input = json!({"device_id":id, "current_device_id":list.current_device_id});
    let result = host
        .call(&view.account.service, "revoke_device", input)
        .await;
    let next = View::fetch(host, view.account.clone()).await;
    let verified = result.is_ok_and(|value| value["ok"] == true)
        && next.list.as_ref().is_some_and(|updated| {
            updated.current_device_id == list.current_device_id
                && updated
                    .devices
                    .iter()
                    .any(|d| d.device_id == id && d.revoked_at_ms.is_some())
        });
    let message = if verified {
        "Device access revoked."
    } else {
        "Couldn’t verify revocation. Refresh to check access before trying again."
    };
    save(host, &next, Some(encode(&view)?), Some((verified, message))).await
}

async fn save(
    host: &impl Host,
    view: &View,
    expected: Option<Value>,
    outcome: Option<(bool, &str)>,
) -> Result<UiActionRes, HostError> {
    if !view.store(host, expected).await? {
        return Ok(crate::api::failed(STALE.into()));
    }
    crate::state::emit_center_updated(host).await?;
    Ok(UiActionRes {
        ok: outcome.is_none_or(|(ok, _)| ok),
        message: outcome.map(|(_, message)| message.into()),
        data: Value::Null,
    })
}
