mod metadata;
mod outputs;

pub(crate) use metadata::touch_session;

use nacho_contracts::session::{
    AppendEventReq, CheckpointGetReq, CheckpointGetRes, CheckpointSaveReq, CreateChildSessionReq,
    CreateSessionReq, DeleteSessionReq, ForkSessionReq, GetEventsQuery, GetEventsRes,
    GetSessionReq, GetSessionRes, ListSessionsRes, SessionEvent, SessionKind, SessionMeta,
};
use nacho_contracts::topics;
use serde_json::Value;

use crate::codec::{self, CHECKPOINTS, SESSIONS};
use crate::fault::Fault;
use crate::store::Store;

pub async fn handle<S: Store + Sync>(store: &S, method: &str, body: &[u8]) -> Result<Value, Fault> {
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
        "project_remote_tail" => crate::remote::window(store, codec::decode(body)?, true).await,
        "project_remote_before" => crate::remote::window(store, codec::decode(body)?, false).await,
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
    let zone_id = request
        .zone_id
        .unwrap_or_else(nacho_contracts::session::default_zone_id);
    if !nacho_contracts::permissions::valid_zone_id(&zone_id) {
        return Err(Fault::new("invalid_zone", "Invalid zone identifier"));
    }
    let now = codec::next_timestamp_ms();
    let meta = SessionMeta {
        zone_id,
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
    let parent = inherited(store, &request.parent_session_id).await?;
    let zone_id = request.zone_id.unwrap_or_else(|| parent.clone());
    if zone_id!=parent && (!nacho_contracts::permissions::valid_zone_id(&zone_id)||!store.allowed(serde_json::json!({"session_id":request.parent_session_id,"target_zone_id":zone_id,"spec_id":"orchestration.delegate"})).await?){
        return Err(Fault::new(
            "zone_forbidden",
            "Cannot delegate into target zone",
        ));
    }
    let now = codec::next_timestamp_ms();
    let meta = SessionMeta {
        zone_id,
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

async fn get_session<S: Store + Sync>(store: &S, request: GetSessionReq) -> Result<Value, Fault> {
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
        "user_message"
            | "assistant_message"
            | "reasoning_summary"
            | "tool_call"
            | "tool_result"
            | "assistant_attachment"
            | "cancelled"
            | "error"
            | "empty_response"
            | "tool_update"
            | "agent_activity"
            | "compacted"
            | "compaction_failed"
            | "compaction_cancelled"
    ) && let Some(payload) = request.payload.as_object_mut()
    {
        payload
            .entry("timestamp_ms")
            .or_insert_with(|| codec::wall_clock_ms().into());
    }
    let event = if let (Some(id), Some(seq)) = (
        request.payload["operation_id"].as_str(),
        request.payload["seq"].as_u64(),
    ) && request.payload["event_kind"] == request.kind
    {
        let Some(event) = append_frame_once(store, &request, id, seq).await? else {
            return Ok(Value::Null);
        };
        event
    } else {
        push_event(store, &request).await?
    };
    touch_session(store, &request.session_id).await?;
    store
        .emit(topics::SESSION_EVENT, codec::encode(&event)?)
        .await?;
    codec::encode(&event)
}

async fn append_frame_once<S: Store + Sync>(
    store: &S,
    request: &AppendEventReq,
    id: &str,
    seq: u64,
) -> Result<Option<SessionEvent>, Fault> {
    use nacho_contracts::storage::{KvComparePutReq, KvPutReq, LogAppendReq, LogCompareAppendReq};
    let namespace = "session_frame_cursor";
    let key = serde_json::json!([request.session_id, id]).to_string();
    let mut conflict = None;
    loop {
        let expected = store.kv_get(namespace, &key).await?;
        if expected
            .as_ref()
            .and_then(Value::as_u64)
            .unwrap_or_default()
            >= seq
        {
            return Ok(None);
        }
        if conflict.as_ref() == Some(&expected) {
            return Err(Fault::new("frame_storage", "Event cursor did not advance"));
        }
        conflict = Some(expected.clone());
        let checkpoint = KvComparePutReq {
            write: KvPutReq {
                namespace: namespace.to_owned(),
                key: key.clone(),
                value: Value::from(seq),
            },
            expected,
        };
        let append = LogAppendReq {
            stream: codec::stream(&request.session_id),
            data: codec::event_record(&request.kind, &request.payload),
        };
        let local_seq = store
            .log_compare_append(LogCompareAppendReq { checkpoint, append })
            .await?;
        if local_seq != 0 {
            return Ok(Some(SessionEvent {
                seq: local_seq,
                session_id: request.session_id.clone(),
                kind: request.kind.clone(),
                payload: request.payload.clone(),
            }));
        }
    }
}

async fn get_events<S: Store + Sync>(store: &S, query: GetEventsQuery) -> Result<Value, Fault> {
    let request = query.req;
    let stream = codec::stream(&request.session_id);
    let entries = if let Some(before_seq) = query.before_seq {
        let limit = request.limit.unwrap_or(100);
        store
            .log_read_before(&stream, request.after_seq, before_seq, limit)
            .await?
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

async fn fork_session<S: Store + Sync>(store: &S, request: ForkSessionReq) -> Result<Value, Fault> {
    let zone_id = inherited(store, &request.source_session_id).await?;
    if store
        .kv_get(SESSIONS, &request.new_session_id)
        .await?
        .is_some()
    {
        return Err(Fault::new("conflict", "Fork destination exists"));
    }
    let forked_from_seq = copy_events(store, &request).await?;
    let now = codec::next_timestamp_ms();
    let meta = SessionMeta {
        zone_id,
        id: request.new_session_id.clone(),
        title: request.title,
        title_source: Default::default(),
        parent_session_id: Some(request.source_session_id),
        forked_from_seq,
        kind: SessionKind::Fork,
        archived: false,
        created_at_ms: now,
        updated_at_ms: now,
    };
    save_meta(store, &meta).await?;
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
    use nacho_contracts::storage::{KvComparePutReq, KvPutReq};
    let expected = store.kv_get(SESSIONS, &meta.id).await?;
    if let Some(value) = &expected
        && serde_json::from_value::<SessionMeta>(value.clone())?.zone_id != meta.zone_id
    {
        return Err(Fault::new("zone_forbidden", "Zone is immutable"));
    }
    let write = KvPutReq {
        namespace: SESSIONS.into(),
        key: meta.id.clone(),
        value: codec::encode(meta)?,
    };
    if !store
        .kv_compare_put(KvComparePutReq { expected, write })
        .await?
    {
        return Err(Fault::new("conflict", "Session changed"));
    }
    Ok(())
}

async fn inherited<S: Store + Sync>(store: &S, id: &str) -> Result<String, Fault> {
    let value = store
        .kv_get(SESSIONS, id)
        .await?
        .ok_or_else(|| Fault::new("thread_not_found", "Missing source"))?;
    Ok(serde_json::from_value::<SessionMeta>(value)?.zone_id)
}

async fn push_event<S: Store + Sync>(
    store: &S,
    request: &AppendEventReq,
) -> Result<SessionEvent, Fault> {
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

async fn copy_events<S: Store + Sync>(
    store: &S,
    request: &ForkSessionReq,
) -> Result<Option<u64>, Fault> {
    let source = codec::stream(&request.source_session_id);
    let target = codec::stream(&request.new_session_id);
    let end = store
        .log_tail(&source, None, 1)
        .await?
        .last()
        .map_or(0, |e| e.seq)
        .min(request.up_to_seq.unwrap_or(u64::MAX));
    let mut cursor = 0;
    let mut copies = outputs::Copies::new();
    while cursor < end {
        let limit = (end - cursor).min(256) as usize;
        let mut page = store.log_read(&source, cursor, Some(limit)).await?;
        page.retain(|e| e.seq <= end);
        let Some(last) = page.last().filter(|e| e.seq > cursor) else {
            break;
        };
        cursor = last.seq;
        outputs::collect(&mut copies, &request.new_session_id, &page);
        for entry in page {
            store.log_append(&target, entry.data).await?;
        }
    }
    outputs::fork(store, &request.new_session_id, copies).await?;
    Ok((cursor > 0).then_some(cursor))
}
