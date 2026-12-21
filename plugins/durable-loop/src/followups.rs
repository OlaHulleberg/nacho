#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex, OnceLock};

use nacho_contracts::agent::{
    FollowUpApplyReq, FollowUpApplyRes, FollowUpItem, FollowUpListReq, FollowUpListRes,
    FollowUpMode, FollowUpOp,
};
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use serde::{Deserialize, Serialize};

use crate::host::{Host, HostError, call_json, call_void};

const NAMESPACE: &str = "loop_followups";

#[derive(Debug, Default, Serialize, Deserialize)]
struct StoredState {
    #[serde(default)]
    next_id: u64,
    #[serde(default)]
    paused: bool,
    #[serde(default)]
    items: Vec<FollowUpItem>,
}

#[cfg(not(target_arch = "wasm32"))]
fn session_lock(session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|error| error.into_inner());
    Arc::clone(
        guard
            .entry(session_id.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
    )
}

async fn load<H: Host>(host: &H, session_id: &str) -> Result<StoredState, HostError> {
    let request = KvGetReq {
        namespace: NAMESPACE.to_owned(),
        key: session_id.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    match response.value {
        Some(value) => serde_json::from_value(value)
            .map_err(|error| HostError::new("followups_decode", error.to_string())),
        None => Ok(StoredState::default()),
    }
}

async fn save<H: Host>(
    host: &H,
    session_id: &str,
    state: &StoredState,
) -> Result<(), HostError> {
    let value = serde_json::to_value(state)
        .map_err(|error| HostError::new("followups_encode", error.to_string()))?;
    let request = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: session_id.to_owned(),
        value,
    };
    call_void(host, services::STORAGE, "kv_put", &request).await
}

fn response(session_id: &str, state: &StoredState, item_id: Option<String>) -> FollowUpApplyRes {
    FollowUpApplyRes {
        session_id: session_id.to_owned(),
        items: state.items.clone(),
        paused: state.paused,
        item_id,
    }
}

pub(crate) async fn list<H: Host>(
    host: &H,
    request: FollowUpListReq,
) -> Result<FollowUpListRes, HostError> {
    let state = load(host, &request.session_id).await?;
    Ok(FollowUpListRes {
        session_id: request.session_id,
        items: state.items,
        paused: state.paused,
    })
}

pub(crate) async fn apply<H: Host>(
    host: &H,
    request: FollowUpApplyReq,
) -> Result<FollowUpApplyRes, HostError> {
    #[cfg(not(target_arch = "wasm32"))]
    let _guard = session_lock(&request.session_id).lock_owned().await;
    let mut state = load(host, &request.session_id).await?;
    let item_id = apply_op(&mut state, request.op)?;
    save(host, &request.session_id, &state).await?;
    Ok(response(&request.session_id, &state, item_id))
}

fn apply_op(state: &mut StoredState, op: FollowUpOp) -> Result<Option<String>, HostError> {
    match op {
        FollowUpOp::Add {
            id,
            mode,
            content,
            images,
            attachments,
        } => add_item(
            state,
            id,
            mode,
            FollowUpBody {
                content,
                images,
                attachments,
            },
        ),
        FollowUpOp::Edit {
            id,
            content,
            images,
            attachments,
        } => edit_item(
            state,
            id,
            FollowUpBody {
                content,
                images,
                attachments,
            },
        ),
        FollowUpOp::SetMode { id, mode } => set_mode(state, id, mode),
        FollowUpOp::Move { id, before_id } => move_item(state, id, before_id),
        FollowUpOp::Remove { id } => remove_item(state, id),
        FollowUpOp::Clear => {
            state.items.clear();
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
    let id = id
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| format!("fu-{}", state.next_id));
    if state.items.iter().any(|item| item.id == id) {
        return Err(HostError::new("id_exists", "follow-up id already exists"));
    }
    let item = FollowUpItem {
        id: id.clone(),
        mode,
        content: body.content,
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
    let item = find_mut(state, &id)?;
    item.content = body.content;
    item.images = body.images;
    item.attachments = body.attachments;
    Ok(Some(id))
}

fn set_mode(
    state: &mut StoredState,
    id: String,
    mode: FollowUpMode,
) -> Result<Option<String>, HostError> {
    let index = find_index(state, &id)?;
    state.items[index].mode = mode;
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

fn remove_item(state: &mut StoredState, id: String) -> Result<Option<String>, HostError> {
    let index = find_index(state, &id)?;
    state.items.remove(index);
    Ok(Some(id))
}

fn validate_body(body: &FollowUpBody, code: &str) -> Result<(), HostError> {
    if body.content.trim().is_empty() && body.images.is_empty() && body.attachments.is_empty() {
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

pub(crate) async fn take_next<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<Option<FollowUpItem>, HostError> {
    #[cfg(not(target_arch = "wasm32"))]
    let _guard = session_lock(session_id).lock_owned().await;
    let mut state = load(host, session_id).await?;
    if state.paused {
        return Ok(None);
    }
    let Some(index) = state
        .items
        .iter()
        .position(|item| item.mode != FollowUpMode::Hold)
    else {
        return Ok(None);
    };
    let item = state.items.remove(index);
    save(host, session_id, &state).await?;
    Ok(Some(item))
}

pub(crate) async fn set_paused<H: Host>(
    host: &H,
    session_id: &str,
    paused: bool,
) -> Result<(), HostError> {
    #[cfg(not(target_arch = "wasm32"))]
    let _guard = session_lock(session_id).lock_owned().await;
    let mut state = load(host, session_id).await?;
    if state.paused == paused {
        return Ok(());
    }
    state.paused = paused;
    save(host, session_id, &state).await
}
