use nacho_contracts::projects::GitStatusRes;
use nacho_contracts::protocol::ParallelCall;
use nacho_contracts::runtime::ComputeStatus;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::timer::{CancelOwnerTimersReq, ScheduleTimerReq};
use nacho_contracts::ui::UiSlotUpdatedEvent;
use nacho_contracts::{services, topics};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::clock;
use crate::compute;
use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{CACHE_NAMESPACE, ID, REFRESH_TOPIC, SLOT_ID};
use crate::projects::{self, ProjectView};
use crate::render::{SURFACE_ID, needs_git_status};
use crate::state::{self, StudioState};

pub(crate) const GIT_STATUS_TTL_MS: u64 = 5_000;
pub(crate) const COMPUTE_STATUS_TTL_MS: u64 = 15_000;
const REFRESH_DELAY_MS: u64 = 10;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct CachedEntry<T> {
    pub fetched_ms: u64,
    pub value: T,
}

impl<T> CachedEntry<T> {
    pub(crate) fn is_fresh(&self, now_ms: u64, ttl_ms: u64) -> bool {
        self.fetched_ms != 0
            && now_ms
                .checked_sub(self.fetched_ms)
                .is_some_and(|age| age < ttl_ms)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefreshKind {
    Compute,
    LocalGit,
    RemoteGit,
}

impl RefreshKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Compute => "compute",
            Self::LocalGit => "local_git",
            Self::RemoteGit => "remote_git",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "compute" => Some(Self::Compute),
            "local_git" => Some(Self::LocalGit),
            "remote_git" => Some(Self::RemoteGit),
            _ => None,
        }
    }
}

pub(crate) fn compute_key(session_id: &str) -> String {
    format!("compute:{session_id}")
}

pub(crate) fn local_git_key(project_id: &str) -> String {
    format!("git:{project_id}")
}

pub(crate) fn remote_git_key(session_id: &str) -> String {
    format!("remote_git:{session_id}")
}

pub(crate) fn kv_get_call(namespace: &str, key: String) -> ParallelCall {
    ParallelCall {
        service: services::STORAGE.to_owned(),
        method: "kv_get".to_owned(),
        input: json!(KvGetReq {
            namespace: namespace.to_owned(),
            key,
        }),
    }
}

pub(crate) fn decode_kv_entry<T: DeserializeOwned>(raw: Option<Value>) -> Option<CachedEntry<T>> {
    let response: KvGetRes = decode(raw?).ok()?;
    decode(response.value?).ok()
}

pub(crate) async fn call_parallel_or_seq<H: Host>(
    host: &H,
    calls: Vec<ParallelCall>,
) -> Vec<Option<Value>> {
    if calls.is_empty() {
        return Vec::new();
    }
    if calls.len() == 1 {
        let Some(call) = calls.into_iter().next() else {
            return Vec::new();
        };
        return vec![host.call(&call.service, &call.method, call.input).await.ok()];
    }
    if let Ok(results) = call_json::<_, _, Vec<Result<Value, String>>>(
        host,
        services::KERNEL_CONTROL,
        "call_parallel",
        &calls,
    )
    .await
        && results.len() == calls.len()
    {
        return results.into_iter().map(Result::ok).collect();
    }
    let mut out = Vec::with_capacity(calls.len());
    for call in calls {
        out.push(host.call(&call.service, &call.method, call.input).await.ok());
    }
    out
}

pub(crate) async fn get_entry<H: Host, T: DeserializeOwned>(
    host: &H,
    key: &str,
) -> Option<CachedEntry<T>> {
    let req = KvGetReq {
        namespace: CACHE_NAMESPACE.to_owned(),
        key: key.to_owned(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await.ok()?;
    decode(res.value?).ok()
}

pub(crate) async fn put_entry<H: Host, T: Serialize>(host: &H, key: &str, value: &T) {
    let Ok(encoded) = encode(&CachedEntry {
        fetched_ms: clock::now_ms(),
        value,
    }) else {
        return;
    };
    let req = KvPutReq {
        namespace: CACHE_NAMESPACE.to_owned(),
        key: key.to_owned(),
        value: encoded,
    };
    let _ = call_void(host, services::STORAGE, "kv_put", &req).await;
}

pub(crate) async fn invalidate_session<H: Host>(host: &H, session_id: &str) {
    invalidate_key::<H, ComputeStatus>(host, &compute_key(session_id)).await;
    invalidate_key::<H, GitStatusRes>(host, &remote_git_key(session_id)).await;
}

pub(crate) async fn invalidate_project<H: Host>(host: &H, project_id: &str) {
    invalidate_key::<H, GitStatusRes>(host, &local_git_key(project_id)).await;
}

async fn invalidate_key<H: Host, T: Serialize + DeserializeOwned>(host: &H, key: &str) {
    let Some(mut entry) = get_entry::<H, T>(host, key).await else {
        return;
    };
    entry.fetched_ms = 0;
    let Ok(encoded) = encode(&entry) else {
        return;
    };
    let req = KvPutReq {
        namespace: CACHE_NAMESPACE.to_owned(),
        key: key.to_owned(),
        value: encoded,
    };
    let _ = call_void(host, services::STORAGE, "kv_put", &req).await;
}

pub(crate) async fn schedule_refresh<H: Host>(
    host: &H,
    kind: RefreshKind,
    target: &str,
    session_id: Option<&str>,
) -> bool {
    let key = match kind {
        RefreshKind::Compute => compute_key(target),
        RefreshKind::LocalGit => local_git_key(target),
        RefreshKind::RemoteGit => remote_git_key(target),
    };
    let req = ScheduleTimerReq {
        timer_id: Some(format!("{REFRESH_TOPIC}:{key}")),
        delay_ms: REFRESH_DELAY_MS,
        topic: REFRESH_TOPIC.to_owned(),
        payload: json!({
            "kind": kind.as_str(),
            "target": target,
            "session_id": session_id,
        }),
        owner_plugin_id: ID.to_owned(),
    };
    call_void(host, services::TIMER, "schedule", &req).await.is_ok()
}

pub(crate) async fn cancel_timers<H: Host>(host: &H) {
    let req = CancelOwnerTimersReq {
        owner_plugin_id: ID.to_owned(),
    };
    let _ = call_void(host, services::TIMER, "cancel_owner", &req).await;
}

pub(crate) async fn emit_slot_updated<H: Host>(
    host: &H,
    session_id: Option<String>,
) -> Result<(), HostError> {
    let event = UiSlotUpdatedEvent {
        plugin_id: Some(ID.to_owned()),
        surface_id: Some(SURFACE_ID.to_owned()),
        slot_id: Some(SLOT_ID.to_owned()),
        session_id,
        kind: Some("workbench_refresh".to_owned()),
    };
    host.emit(topics::UI_SLOT_UPDATED, encode(&event)?).await
}

pub(crate) async fn handle_refresh_event<H: Host>(
    host: &H,
    payload: Value,
) -> Result<(), HostError> {
    let Some(kind) = payload["kind"].as_str().and_then(RefreshKind::parse) else {
        return Ok(());
    };
    let Some(target) = payload["target"].as_str().filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let session_id = payload["session_id"].as_str().map(str::to_owned);
    let changed = match kind {
        RefreshKind::Compute => refresh_compute(host, target).await,
        RefreshKind::LocalGit => refresh_local_git(host, target).await,
        RefreshKind::RemoteGit => refresh_remote_git(host, target).await,
    };
    if changed {
        let _ = emit_slot_updated(host, session_id).await;
    }
    Ok(())
}

async fn refresh_compute<H: Host>(host: &H, session_id: &str) -> bool {
    let fresh = compute::load_status_live(host, session_id).await;
    let key = compute_key(session_id);
    let previous = get_entry::<H, ComputeStatus>(host, &key).await;
    let mut changed = match previous.as_ref().map(|entry| &entry.value) {
        Some(prev) => prev != &fresh,
        None => fresh != ComputeStatus::default(),
    };
    put_entry(host, &key, &fresh).await;
    if compute::is_remote(&fresh)
        && let Ok(studio) = state::load(host).await
        && !studio.closed()
        && needs_git_status(&studio.drawer)
        && studio.selected_session_id.as_deref() == Some(session_id)
    {
        changed |= refresh_remote_git(host, session_id).await;
    }
    changed
}

async fn refresh_local_git<H: Host>(host: &H, project_id: &str) -> bool {
    let Some(fresh) = projects::git_status_by_id(host, project_id).await else {
        return false;
    };
    let key = local_git_key(project_id);
    let previous = get_entry::<H, GitStatusRes>(host, &key).await;
    let changed = previous.as_ref().map(|entry| &entry.value) != Some(&fresh);
    put_entry(host, &key, &fresh).await;
    changed
}

async fn refresh_remote_git<H: Host>(host: &H, session_id: &str) -> bool {
    let fresh = compute::remote_git_status_live(host, session_id).await;
    let key = remote_git_key(session_id);
    let previous = get_entry::<H, GitStatusRes>(host, &key).await;
    let changed = match previous.as_ref().map(|entry| &entry.value) {
        Some(prev) => prev != &fresh,
        None => !fresh.files.is_empty(),
    };
    put_entry(host, &key, &fresh).await;
    changed
}

pub(crate) async fn force_refresh<H: Host>(
    host: &H,
    studio: &StudioState,
    view: &ProjectView,
) -> Result<(), HostError> {
    let mut is_remote = false;
    if let Some(sid) = studio.selected_session_id.as_deref() {
        let status = compute::load_status_live(host, sid).await;
        is_remote = compute::is_remote(&status);
        put_entry(host, &compute_key(sid), &status).await;
    }
    if needs_git_status(&studio.drawer) {
        if let Some(project) = view.active.as_ref()
            && let Some(status) = projects::git_status_by_id(host, &project.id).await
        {
            put_entry(host, &local_git_key(&project.id), &status).await;
        }
        if is_remote && let Some(sid) = studio.selected_session_id.as_deref() {
            let remote = compute::remote_git_status_live(host, sid).await;
            put_entry(host, &remote_git_key(sid), &remote).await;
        }
    }
    emit_slot_updated(host, studio.selected_session_id.clone()).await
}
