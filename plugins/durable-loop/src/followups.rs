#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex, OnceLock};

use nacho_contracts::agent::{
    FollowUpApplyReq, FollowUpApplyRes, FollowUpDelivery, FollowUpItem, FollowUpListReq,
    FollowUpListRes, FollowUpMode, FollowUpOp, LoopCheckpoint, LoopPhase,
};
use nacho_contracts::services;
use nacho_contracts::storage::{KvComparePutReq, KvGetReq, KvGetRes, KvPutReq};
use serde::{Deserialize, Serialize};

use crate::host::{Host, HostError, call_json, encode};
use crate::store;

pub(crate) mod steering;

const NAMESPACE: &str = "loop_followups";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StoredState {
    #[serde(default)]
    pub rev: u64,
    #[serde(default)]
    pub released: std::collections::BTreeMap<String, u64>,
    #[serde(default)]
    pub next_id: u64,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub items: Vec<FollowUpItem>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub in_flight: std::collections::BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub declined: std::collections::BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recorded: Vec<(u64, FollowUpItem)>,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn session_lock(session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|error| error.into_inner());
    Arc::clone(
        guard
            .entry(session_id.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
    )
}

const MAX_ATTEMPTS: usize = 16;

pub use crate::host::HostFuture;

pub struct Snapshot {
    pub expected: Option<serde_json::Value>,
    pub state: StoredState,
}

pub trait FollowUpStore: Send + Sync {
    fn load<'a>(&'a self, sid: &'a str) -> HostFuture<'a, Result<Snapshot, HostError>>;
    fn commit<'a>(
        &'a self,
        sid: &'a str,
        snapshot: Snapshot,
    ) -> HostFuture<'a, Result<bool, HostError>>;
}

async fn load(host: &impl Host, sid: &str) -> Result<Snapshot, HostError> {
    let kv = KvFollowUpStore(host);
    host.followups().unwrap_or(&kv).load(sid).await
}

async fn commit(host: &impl Host, sid: &str, mut snapshot: Snapshot) -> Result<bool, HostError> {
    snapshot.state.rev += 1;
    let kv = KvFollowUpStore(host);
    host.followups().unwrap_or(&kv).commit(sid, snapshot).await
}

struct KvFollowUpStore<'a, H>(&'a H);
impl<H: Host> FollowUpStore for KvFollowUpStore<'_, H> {
    fn load<'a>(&'a self, session_id: &'a str) -> HostFuture<'a, Result<Snapshot, HostError>> {
        Box::pin(async move {
            let host = self.0;
            let request = KvGetReq {
                namespace: NAMESPACE.to_owned(),
                key: session_id.to_owned(),
            };
            let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
            let mut state = match &response.value {
                Some(value) => StoredState::deserialize(value)
                    .map_err(|error| HostError::new("followups_decode", error.to_string()))?,
                None => StoredState::default(),
            };
            if state.items.is_empty() {
                state.paused = false;
            }
            Ok(Snapshot {
                expected: response.value,
                state,
            })
        })
    }
    fn commit<'a>(
        &'a self,
        session_id: &'a str,
        snapshot: Snapshot,
    ) -> HostFuture<'a, Result<bool, HostError>> {
        Box::pin(async move {
            let host = self.0;
            let request = KvComparePutReq {
                expected: snapshot.expected,
                write: KvPutReq {
                    namespace: NAMESPACE.to_owned(),
                    key: session_id.to_owned(),
                    value: encode(&snapshot.state)?,
                },
            };
            call_json(host, services::STORAGE, "kv_compare_put", &request).await
        })
    }
}
fn conflict() -> HostError {
    HostError::new("queue_busy", "The follow-up queue changed. Please retry.")
}

fn response(session_id: &str, state: &StoredState, item_id: Option<String>) -> FollowUpApplyRes {
    FollowUpApplyRes {
        rev: state.rev,
        started: false,
        already_dispatched: None,
        session_id: session_id.to_owned(),
        items: state.items.clone(),
        paused: state.paused,
        item_id,
        removed: None,
    }
}

pub(crate) async fn list<H: Host>(
    host: &H,
    request: FollowUpListReq,
) -> Result<FollowUpListRes, HostError> {
    let state = load(host, &request.session_id).await?.state;
    Ok(FollowUpListRes {
        rev: state.rev,
        session_id: request.session_id,
        items: state.items,
        paused: state.paused,
    })
}

pub(crate) async fn apply<H: Host>(
    host: &H,
    request: FollowUpApplyReq,
) -> Result<FollowUpApplyRes, HostError> {
    let target = steering::target(host, &request).await?;
    for _ in 0..MAX_ATTEMPTS {
        let mut snapshot = load(host, &request.session_id).await?;
        let state = &mut snapshot.state;
        let result = state.apply(&request.session_id, request.op.clone(), &target)?;
        if result.rev == state.rev {
            return Ok(result);
        }
        if commit(host, &request.session_id, snapshot).await? {
            return target.dispatch(host, result).await;
        }
    }
    Err(conflict())
}

fn ensure_editable(state: &StoredState, op: &FollowUpOp) -> Result<(), HostError> {
    if let FollowUpOp::Edit { id, .. }
    | FollowUpOp::Remove { id }
    | FollowUpOp::Take { id }
    | FollowUpOp::SetMode { id, .. }
    | FollowUpOp::Move { id, .. } = op
        && state.in_flight.contains_key(id)
    {
        return Err(HostError::new(
            "already_sent",
            "This message has already been sent.",
        ));
    }
    Ok(())
}

fn apply_op(
    state: &mut StoredState,
    op: FollowUpOp,
    removed: &mut Option<FollowUpItem>,
) -> Result<Option<String>, HostError> {
    ensure_editable(state, &op)?;
    match op {
        FollowUpOp::Add {
            id,
            mode,
            content,
            audio,
            images,
            attachments,
        } => add_item(
            state,
            id,
            mode,
            FollowUpBody {
                content,
                audio,
                images,
                attachments,
            },
        ),
        FollowUpOp::Edit {
            id,
            content,
            audio,
            images,
            attachments,
        } => edit_item(
            state,
            id,
            FollowUpBody {
                content,
                audio,
                images,
                attachments,
            },
        ),
        FollowUpOp::SetMode { id, mode } => set_mode(state, id, mode),
        FollowUpOp::Move { id, before_id } => move_item(state, id, before_id),
        FollowUpOp::Remove { id } => remove_item(state, &id).map(|item| Some(item.id)),
        FollowUpOp::Take { id } => {
            *removed = Some(remove_item(state, &id)?);
            Ok(Some(id))
        }
        FollowUpOp::Clear => {
            state
                .items
                .retain(|item| state.in_flight.contains_key(&item.id));
            state
                .declined
                .retain(|id, _| state.items.iter().any(|item| item.id == *id));
            state.paused = false;
            Ok(None)
        }
        FollowUpOp::SetPaused { paused } => {
            state.paused = paused;
            Ok(None)
        }
    }
}

struct FollowUpBody {
    content: String,
    audio: Vec<nacho_contracts::llm::AudioAttachment>,
    images: Vec<nacho_contracts::llm::ImageAttachment>,
    attachments: Vec<nacho_contracts::file_store::AttachmentRef>,
}

fn add_item(
    state: &mut StoredState,
    id: Option<String>,
    mode: FollowUpMode,
    body: FollowUpBody,
) -> Result<Option<String>, HostError> {
    validate_body(&body, "empty_followup")?;
    state.next_id = state.next_id.saturating_add(1);
    let mut id = id
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| format!("fu-{}", state.next_id));
    while state.items.iter().any(|item| item.id == id) {
        state.next_id += 1;
        id = format!("fu-{}", state.next_id);
    }
    let item = FollowUpItem {
        id: id.clone(),
        mode,
        delivery: FollowUpDelivery::Waiting,
        content: body.content,
        audio: body.audio,
        images: body.images,
        attachments: body.attachments,
    };
    if mode == FollowUpMode::Interrupt {
        state.items.insert(0, item);
        state.paused = false;
    } else {
        state.items.push(item);
    }
    Ok(Some(id))
}

fn edit_item(
    state: &mut StoredState,
    id: String,
    body: FollowUpBody,
) -> Result<Option<String>, HostError> {
    validate_body(&body, "empty_followup")?;
    state.released.remove(&id);
    let item = find_mut(state, &id)?;
    item.content = body.content;
    item.images = body.images;
    item.audio = body.audio;
    item.attachments = body.attachments;
    Ok(Some(id))
}

fn set_mode(
    state: &mut StoredState,
    id: String,
    mode: FollowUpMode,
) -> Result<Option<String>, HostError> {
    let index = find_index(state, &id)?;
    state.released.remove(&id);
    state.items[index].mode = mode;
    state.items[index].delivery = FollowUpDelivery::Waiting;
    if mode == FollowUpMode::Interrupt {
        let item = state.items.remove(index);
        state.items.insert(0, item);
        state.paused = false;
    }
    Ok(Some(id))
}

fn move_item(
    state: &mut StoredState,
    id: String,
    before_id: Option<String>,
) -> Result<Option<String>, HostError> {
    let index = find_index(state, &id)?;
    if before_id.as_deref() == Some(id.as_str()) {
        return Err(HostError::new("invalid_move", "cannot move before itself"));
    }
    let item = state.items.remove(index);
    let insert = match before_id {
        Some(before_id) => find_index(state, &before_id)?,
        None => state.items.len(),
    };
    state.items.insert(insert, item);
    Ok(Some(id))
}

fn remove_item(state: &mut StoredState, id: &str) -> Result<FollowUpItem, HostError> {
    let index = find_index(state, id)?;
    state.declined.remove(id);
    Ok(state.items.remove(index))
}

fn validate_body(body: &FollowUpBody, code: &str) -> Result<(), HostError> {
    if body.content.trim().is_empty()
        && body.images.is_empty()
        && body.audio.is_empty()
        && body.attachments.is_empty()
    {
        return Err(HostError::new(code, "follow-up message is empty"));
    }
    Ok(())
}

fn find_index(state: &StoredState, id: &str) -> Result<usize, HostError> {
    state
        .items
        .iter()
        .position(|item| item.id == id)
        .ok_or_else(|| HostError::new("not_found", format!("follow-up {id} not found")))
}

fn find_mut<'a>(state: &'a mut StoredState, id: &str) -> Result<&'a mut FollowUpItem, HostError> {
    state
        .items
        .iter_mut()
        .find(|item| item.id == id)
        .ok_or_else(|| HostError::new("not_found", format!("follow-up {id} not found")))
}

pub(crate) async fn take_next(
    host: &impl Host,
    session_id: &str,
) -> Result<Option<(FollowUpItem, LoopCheckpoint)>, HostError> {
    for _ in 0..MAX_ATTEMPTS {
        if !load(host, session_id).await?.state.runnable() {
            return Ok(None);
        }
        store::require_local(host, session_id).await?;
        let Some(checkpoint) = store::load(host, session_id).await? else {
            return Ok(None);
        };
        let mut snapshot = load(host, session_id).await?;
        let state = &mut snapshot.state;
        if state.paused {
            return Ok(None);
        }
        let Some(index) = state.items.iter().position(|item| {
            item.mode != FollowUpMode::Hold && !state.in_flight.contains_key(&item.id)
        }) else {
            return Ok(None);
        };
        let item = state.items.remove(index);
        state.released.remove(&item.id);
        state.declined.remove(&item.id);
        if item.mode != FollowUpMode::Interrupt
            && (host.followups().is_none()
                || matches!(checkpoint.phase, LoopPhase::PendingApproval { .. }))
            && !matches!(checkpoint.phase, LoopPhase::Idle)
            && !crate::machine::terminal(&checkpoint.phase)
        {
            return Ok(None);
        }
        if commit(host, session_id, snapshot).await? {
            steering::notify(host, session_id).await;
            return Ok(Some((item, checkpoint)));
        }
    }
    Err(conflict())
}

pub(crate) async fn restore(
    host: &impl Host,
    session_id: &str,
    mut item: FollowUpItem,
) -> Result<(), HostError> {
    item.delivery = FollowUpDelivery::Waiting;
    for _ in 0..MAX_ATTEMPTS {
        let mut snapshot = load(host, session_id).await?;
        let state = &mut snapshot.state;
        if state.items.iter().any(|other| other.id == item.id) {
            return Err(conflict());
        }
        state.items.insert(0, item.clone());
        state.paused = true;
        if commit(host, session_id, snapshot).await? {
            return Ok(());
        }
    }
    Err(conflict())
}

pub(crate) async fn pause_pending(host: &impl Host, session_id: &str) -> Result<(), HostError> {
    for _ in 0..MAX_ATTEMPTS {
        let mut snapshot = load(host, session_id).await?;
        if snapshot.state.items.is_empty() || snapshot.state.paused {
            return Ok(());
        }
        snapshot.state.paused = true;
        if commit(host, session_id, snapshot).await? {
            return Ok(());
        }
    }
    Err(conflict())
}

pub use steering::Target;
impl StoredState {
    pub fn runnable(&self) -> bool {
        !self.paused
            && self
                .items
                .iter()
                .any(|it| it.mode != FollowUpMode::Hold && !self.in_flight.contains_key(&it.id))
    }
    pub fn apply(
        &mut self,
        sid: &str,
        op: FollowUpOp,
        target: &Target,
    ) -> Result<FollowUpApplyRes, HostError> {
        if let FollowUpOp::Add { id: Some(id), .. } = &op
            && self.items.iter().any(|it| it.id == *id)
        {
            let mut res = response(sid, self, Some(id.clone()));
            res.already_dispatched = Some(self.in_flight.contains_key(id));
            return Ok(res);
        }
        let mut removed = None;
        let id = apply_op(self, op, &mut removed)?;
        if let Some(id) = &id {
            target.reserve(self, id)?;
        }
        self.released
            .retain(|id, _| self.items.iter().any(|it| it.id == *id));
        if self.items.is_empty() {
            self.paused = false;
        }
        let mut result = response(sid, self, id);
        result.rev += 1;
        result.removed = removed;
        Ok(result)
    }
}
