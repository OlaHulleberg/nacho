mod metadata;
mod outputs;

pub(crate) use metadata::touch_session;

use nacho_contracts::session::{
    AppendEventReq, CheckpointGetReq, CheckpointGetRes, CheckpointSaveReq, CreateChildSessionReq,
    CreateSessionReq, DeleteSessionReq, ForkSessionReq, GetEventsQuery, GetEventsRes,
    GetSessionReq, GetSessionRes, ListSessionsRes, SessionEvent, SessionKind, SessionMeta,
};
use nacho_contracts::topics;
use nacho_contracts::storage::LogEntry;
use serde_json::Value;

use crate::codec::{self, CHECKPOINTS, SESSIONS};
use crate::fault::Fault;
use crate::store::Store;

pub async fn handle<S: Store + Sync>(
    store: &S,
    method: &str,
    body: &[u8],
) -> Result<Value, Fault> {
    match method {
        "create_session" => create_session(store, codec::decode(body)?).await,
        "create_child_session" => create_child_session(store, codec::decode(body)?).await,
        "get_session" => get_session(store, codec::decode(body)?).await,
        "delete_session" => delete_session(store, codec::decode(body)?).await,
        "set_title" => metadata::set_title(store, codec::decode(body)?).await,
        "set_archived" => metadata::set_archived(store, codec::decode(body)?).await,
        "fork_session" => fork_session(store, codec::decode(body)?).await,
        "list_sessions" => list_sessions(store).await,
        _ => handle_events(store, method, body).await,
    }
}

async fn handle_events<S: Store + Sync>(
    store: &S,
    method: &str,
    body: &[u8],
) -> Result<Value, Fault> {
    match method {
        "project_remote" => crate::remote::project(store, codec::decode(body)?).await,
        "project_remote_batch" => crate::remote::project_batch(store, codec::decode(body)?).await,
        "append_event" => append_event(store, codec::decode(body)?).await,
        "get_events" => get_events(store, codec::decode(body)?).await,
        "get_checkpoint" => get_checkpoint(store, codec::decode(body)?).await,
        "save_checkpoint" => save_checkpoint(store, codec::decode(body)?).await,
        other => Err(Fault::new(
            "unknown_method",
            format!("unsupported method session.{other}"),
        )),
    }
}

async fn create_session<S: Store + Sync>(
    store: &S,
    request: CreateSessionReq,
) -> Result<Value, Fault> {
    let now = codec::next_timestamp_ms();
    let meta = SessionMeta {
        id: request.id,
        title: request.title,
        title_source: Default::default(),
        parent_session_id: None,
        forked_from_seq: None,
        kind: SessionKind::Thread,
        archived: false,
        created_at_ms: now,
        updated_at_ms: now,
    };
    save_meta(store, &meta).await?;
    codec::encode(&meta)
}

async fn create_child_session<S: Store + Sync>(
    store: &S,
    request: CreateChildSessionReq,
) -> Result<Value, Fault> {
    let now = codec::next_timestamp_ms();
    let meta = SessionMeta {
        id: request.id,
        title: request.title,
        title_source: Default::default(),
        parent_session_id: Some(request.parent_session_id),
        forked_from_seq: None,
        kind: SessionKind::Subagent,
        archived: false,
        created_at_ms: now,
        updated_at_ms: now,
    };
    save_meta(store, &meta).await?;
    codec::encode(&meta)
}

async fn get_session<S: Store + Sync>(
    store: &S,
    request: GetSessionReq,
) -> Result<Value, Fault> {
    let session = store
        .kv_get(SESSIONS, &request.id)
        .await?
        .map(serde_json::from_value)
        .transpose()?;
    codec::encode(&GetSessionRes { session })
}

async fn delete_session<S: Store + Sync>(
    store: &S,
    request: DeleteSessionReq,
) -> Result<Value, Fault> {
    let releases = outputs::releases(store, &request.id).await?;
    store.kv_delete(SESSIONS, &request.id).await?;
    outputs::release(store, &request.id, releases).await?;
    store.kv_delete(CHECKPOINTS, &request.id).await?;
    Ok(Value::Null)
}

async fn append_event<S: Store + Sync>(
    store: &S,
    mut request: AppendEventReq,
) -> Result<Value, Fault> {
    if matches!(
        request.kind.as_str(),
        "user_message" | "assistant_message" | "reasoning_summary" | "tool_call" | "tool_result"
            | "assistant_attachment" | "cancelled" | "error" | "empty_response"
    ) && let Some(payload) = request.payload.as_object_mut()
    {
        payload.entry("timestamp_ms").or_insert_with(|| codec::wall_clock_ms().into());
    }
    let event = push_event(store, &request).await?;
    touch_session(store, &request.session_id).await?;
    store.emit(topics::SESSION_EVENT, codec::encode(&event)?).await?;
    codec::encode(&event)
}

async fn get_events<S: Store + Sync>(
    store: &S,
    query: GetEventsQuery,
) -> Result<Value, Fault> {
    let request = query.req;
    let stream = codec::stream(&request.session_id);
    let entries = if let Some(before_seq) = query.before_seq {
        let limit = request.limit.unwrap_or(100);
        store
            .log_tail(&stream, Some(before_seq), limit)
            .await?
            .into_iter()
            .filter(|entry| entry.seq > request.after_seq)
            .collect()
    } else {
        store
            .log_read_all(&stream, request.after_seq, request.limit)
            .await?
    };
    let events = entries
        .into_iter()
        .map(|entry| codec::event_from_record_owned(entry.seq, &request.session_id, entry.data))
        .collect();
    codec::encode(&GetEventsRes { events })
}

async fn fork_session<S: Store + Sync>(
    store: &S,
    request: ForkSessionReq,
) -> Result<Value, Fault> {
    let entries = read_up_to(store, &request.source_session_id, request.up_to_seq).await?;
    let now = codec::next_timestamp_ms();
    let meta = SessionMeta {
        id: request.new_session_id.clone(),
        title: request.title,
        title_source: Default::default(),
        parent_session_id: Some(request.source_session_id),
        forked_from_seq: entries.iter().map(|entry| entry.seq).max(),
        kind: SessionKind::Fork,
        archived: false,
        created_at_ms: now,
        updated_at_ms: now,
    };
    outputs::fork(store, &request.new_session_id, &entries).await?;
    save_meta(store, &meta).await?;
    copy_events(store, &request.new_session_id, entries).await?;
    codec::encode(&meta)
}

async fn list_sessions<S: Store + Sync>(store: &S) -> Result<Value, Fault> {
    let entries = store.kv_list(SESSIONS, "").await?;
    let sessions = entries
        .into_iter()
        .map(|entry| serde_json::from_value::<SessionMeta>(entry.value))
        .collect::<Result<Vec<_>, _>>()?;
    codec::encode(&ListSessionsRes {
        sessions: codec::sorted(sessions),
    })
}

async fn get_checkpoint<S: Store + Sync>(
    store: &S,
    request: CheckpointGetReq,
) -> Result<Value, Fault> {
    let checkpoint = store.kv_get(CHECKPOINTS, &request.session_id).await?;
    codec::encode(&CheckpointGetRes { checkpoint })
}

async fn save_checkpoint<S: Store + Sync>(
    store: &S,
    request: CheckpointSaveReq,
) -> Result<Value, Fault> {
    store
        .kv_put(CHECKPOINTS, &request.session_id, request.checkpoint)
        .await?;
    Ok(Value::Null)
}

async fn save_meta<S: Store + Sync>(store: &S, meta: &SessionMeta) -> Result<(), Fault> {
    store.kv_put(SESSIONS, &meta.id, codec::encode(meta)?).await
}

async fn push_event<S: Store + Sync>(store: &S, request: &AppendEventReq) -> Result<SessionEvent, Fault> {
    let record = codec::event_record(&request.kind, &request.payload);
    let seq = store
        .log_append(&codec::stream(&request.session_id), record)
        .await?;
    Ok(SessionEvent {
        seq,
        session_id: request.session_id.clone(),
        kind: request.kind.clone(),
        payload: request.payload.clone(),
    })
}

async fn read_up_to<S: Store + Sync>(
    store: &S,
    session_id: &str,
    up_to_seq: Option<u64>,
) -> Result<Vec<LogEntry>, Fault> {
    let entries = store.log_read_all(&codec::stream(session_id), 0, None).await?;
    Ok(entries
        .into_iter()
        .filter(|entry| up_to_seq.is_none_or(|limit| entry.seq <= limit))
        .collect())
}

async fn copy_events<S: Store + Sync>(
    store: &S,
    session_id: &str,
    entries: Vec<LogEntry>,
) -> Result<(), Fault> {
    for entry in entries {
        store
            .log_append(&codec::stream(session_id), entry.data)
            .await?;
    }
    Ok(())
}