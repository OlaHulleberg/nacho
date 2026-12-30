mod delivery;
mod filter;
mod managed;
mod program;
mod relay;
mod tools;
pub(crate) use managed::apply;
pub(crate) use program::authorize_run;
pub(crate) use relay::{POLL, poll};

use std::collections::VecDeque;

use nacho_contracts::llm::PermissionMode;
use nacho_contracts::services;
use nacho_contracts::storage::{
    KvComparePutReq, KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, decode, encode};
use crate::webhook;

pub(crate) use delivery::{TOPIC, receive, restore, tick};
pub(crate) use tools::{definitions, invoke};

const NS: &str = "automation_listeners";
const RETRIES: usize = 8;

#[derive(Clone, Deserialize, Serialize)]
struct Pending {
    delivery: String,
    event: String,
    #[serde(flatten)]
    task: Task,
    attempts: u32,
    lease_until: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Task {
    Prompt(String),
    Input(Value),
}

#[derive(Clone, Deserialize, Serialize)]
struct Receipt {
    delivery: String,
    digest: [u8; 32],
}

#[derive(Clone, Deserialize, Serialize)]
struct Listener {
    id: String,
    target_session_id: String,
    config: filter::Config,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_zone: Option<nacho_contracts::permissions::ZoneGrants>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    permission_mode: Option<PermissionMode>,
    enabled: bool,
    #[serde(default)]
    revision: u64,
    #[serde(default)]
    changing_until: u64,
    #[serde(default)]
    local: bool,
    #[serde(default)]
    hook_id: Option<u64>,
    created_at_ms: u64,
    run_count: u64,
    last_event: Option<String>,
    last_status: Option<String>,
    last_run_at_ms: Option<u64>,
    last_error: Option<String>,
    receipts: VecDeque<Receipt>,
    pending: VecDeque<Pending>,
}

impl Listener {
    fn exhausted(&self, now: u64) -> bool {
        self.config.expires_at_ms.is_some_and(|at| now >= at)
            || self
                .config
                .max_runs
                .is_some_and(|limit| self.run_count >= limit)
    }

    fn view(&self, host: &impl Host) -> Value {
        let session = &self.target_session_id;
        let mut view = json!(&self.config);
        view["id"] = json!(self.id);
        view["kind"] = json!("listener");
        if let Some(mode) = self.permission_mode {
            view["permission_mode"] = json!(mode);
            view["created_by"] = json!(session);
            view["revision"] = json!(self.revision);
            view["enabled"] = json!(self.enabled);
            view["trigger"] = json!({"type":"github","config":{
                "repository":self.config.repository,"events":self.config.events,
                "include_self":self.config.include_self
            }});
            if let Some(fields) = view.as_object_mut() {
                for key in ["prompt", "repository", "events", "include_self"] {
                    fields.remove(key);
                }
            }
        } else {
            view["legacy"] = json!(true);
        }
        view["target_session_id"] = json!(session);
        view["hook_id"] = json!(self.hook_id);
        if self.hook_id.is_some() {
            view["delivery"] = json!(if self.local { "desktop" } else { "cloud" });
        }
        view["created_at_ms"] = json!(self.created_at_ms);
        view["status"] = json!(if self.changing_until > host.now_ms() {
            "syncing"
        } else if self.hook_id.is_none() {
            "setup_failed"
        } else if self.exhausted(host.now_ms()) {
            "done"
        } else if self.enabled {
            "active"
        } else {
            "paused"
        });
        view["run_count"] = json!(self.run_count);
        view["last_event"] = json!(self.last_event);
        view["last_status"] = json!(self.last_status);
        view["last_run_at_ms"] = json!(self.last_run_at_ms);
        view["last_error"] = json!(self.last_error);
        view["pending_count"] = json!(self.pending.len());
        view
    }
}

async fn load(host: &impl Host, id: &str) -> Result<Option<Listener>, HostError> {
    let request = KvGetReq {
        namespace: NS.into(),
        key: id.into(),
    };
    let result: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    result.value.map(decode).transpose()
}

async fn list(host: &impl Host) -> Result<Vec<Listener>, HostError> {
    let request = KvListReq {
        namespace: NS.into(),
        prefix: "listener-".into(),
    };
    let result: KvListRes = call_json(host, services::STORAGE, "kv_list", &request).await?;
    result
        .entries
        .into_iter()
        .map(|entry| decode(entry.value))
        .collect()
}

async fn save(
    host: &impl Host,
    expected: Option<&Listener>,
    item: &Listener,
) -> Result<bool, HostError> {
    let request = KvComparePutReq {
        expected: expected.map(encode).transpose()?,
        write: KvPutReq {
            namespace: NS.into(),
            key: item.id.clone(),
            value: encode(item)?,
        },
    };
    call_json(host, services::STORAGE, "kv_compare_put", &request).await
}

fn conflict() -> HostError {
    HostError::new("conflict", "Listener changed concurrently; retry")
}

async fn changed(host: &impl Host, item: &Listener) {
    let _ = host.emit(crate::manifest::UI_TOPIC, item.view(host)).await;
}
