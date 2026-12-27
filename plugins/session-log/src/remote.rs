use nacho_contracts::session::{RemoteEventBatchReq, RemoteEventReq, SessionEvent};
use nacho_contracts::storage::{
    KvComparePutReq, KvPutReq, LogAppendReq, LogCompareAppendBatchReq, LogCompareAppendReq,
};
use nacho_contracts::topics;
use nacho_contracts::usage::{REMOTE_USAGE_STREAM, UsageRecord};
use serde_json::{Value, json};

use crate::api::touch_session;
use crate::codec;
use crate::fault::Fault;
use crate::store::Store;

const CURSORS: &str = "remote_event_cursor";

pub(crate) async fn project<S: Store + Sync>(
    store: &S,
    req: RemoteEventReq,
) -> Result<Value, Fault> {
    let key = json!([req.source, req.session_id]).to_string();
    let current = store.kv_get(CURSORS, &key).await?;
    let cursor = current
        .as_ref()
        .map_or(0, |v| v.as_u64().unwrap_or_default());
    let Some(mut event) = req.event else {
        return Ok(json!(cursor));
    };
    if event.session_id != req.session_id || event.seq == 0 {
        return Err(Fault::new("remote_event", "Invalid remote event identity"));
    }
    if event.seq != cursor.saturating_add(1) {
        return Ok(json!(cursor));
    }
    let checkpoint = KvComparePutReq {
        write: KvPutReq {
            namespace: CURSORS.to_owned(),
            key: key.clone(),
            value: json!(event.seq),
        },
        expected: current,
    };
    let append = projection(&event)?;
    let local_seq = store
        .log_compare_append(LogCompareAppendReq { checkpoint, append })
        .await?;
    if local_seq == 0 {
        return Ok(store.kv_get(CURSORS, &key).await?.unwrap_or(json!(0)));
    }
    let remote_seq = event.seq;
    event.seq = local_seq;
    emit_projected(store, &event, true, !req.live).await?;
    Ok(json!(remote_seq))
}

struct BatchMeta {
    remote_seq: u64,
    kind: String,
    delegated_payload: Option<Value>,
}

pub(crate) async fn project_batch<S: Store + Sync>(
    store: &S,
    req: RemoteEventBatchReq,
) -> Result<Value, Fault> {
    let key = json!([req.source, req.session_id]).to_string();
    let current = store.kv_get(CURSORS, &key).await?;
    let cursor = current
        .as_ref()
        .map_or(0, |v| v.as_u64().unwrap_or_default());
    let todo = collect_contiguous(&req.session_id, cursor, req.events)?;
    let Some(last_remote) = todo.last().map(|ev| ev.seq) else {
        return Ok(json!(cursor));
    };
    let mut items = Vec::with_capacity(todo.len());
    let mut appends = Vec::with_capacity(todo.len());
    for event in todo {
        let delegated_payload = (event.kind == "delegated_task_updated")
            .then(|| event.payload.clone());
        items.push(BatchMeta {
            remote_seq: event.seq,
            kind: event.kind.clone(),
            delegated_payload,
        });
        appends.push(projection_owned(event)?);
    }
    let batch = LogCompareAppendBatchReq {
        checkpoint: KvComparePutReq {
            write: KvPutReq {
                namespace: CURSORS.to_owned(),
                key: key.clone(),
                value: json!(last_remote),
            },
            expected: current,
        },
        appends,
    };
    match store.log_compare_append_batch(&batch).await {
        Ok(seqs) if seqs.len() == items.len() => {
            finish_batch(store, &req.session_id, items, seqs, last_remote).await
        }
        Ok(_) => Ok(store.kv_get(CURSORS, &key).await?.unwrap_or(json!(0))),
        Err(err) if err.code == "unknown_method" => {
            let events = rebuild_events(&req.session_id, items, batch.appends);
            project_sequential_fallback(store, &req.source, &req.session_id, events, cursor).await
        }
        Err(err) => Err(err),
    }
}

fn rebuild_events(
    session_id: &str,
    items: Vec<BatchMeta>,
    appends: Vec<LogAppendReq>,
) -> Vec<SessionEvent> {
    items
        .into_iter()
        .zip(appends)
        .map(|(item, mut append)| {
            let payload = if item.kind == "usage_recorded" {
                append.data
            } else {
                append
                    .data
                    .get_mut("payload")
                    .map(Value::take)
                    .unwrap_or(Value::Null)
            };
            SessionEvent {
                seq: item.remote_seq,
                session_id: session_id.to_owned(),
                kind: item.kind,
                payload,
            }
        })
        .collect()
}

fn collect_contiguous(
    session_id: &str,
    cursor: u64,
    events: Vec<SessionEvent>,
) -> Result<Vec<SessionEvent>, Fault> {
    let mut expected = cursor.saturating_add(1);
    let mut out = Vec::with_capacity(events.len());
    for event in events {
        if event.session_id != session_id || event.seq == 0 {
            return Err(Fault::new("remote_event", "Invalid remote event identity"));
        }
        if event.seq <= cursor {
            continue;
        }
        if event.seq != expected {
            break;
        }
        expected = expected.saturating_add(1);
        out.push(event);
    }
    Ok(out)
}

async fn finish_batch<S: Store + Sync>(
    store: &S,
    session_id: &str,
    items: Vec<BatchMeta>,
    seqs: Vec<u64>,
    last_remote: u64,
) -> Result<Value, Fault> {
    let mut has_usage = false;
    let mut has_non_usage = false;
    let mut last_summary: Option<(u64, String)> = None;
    for (item, local_seq) in items.into_iter().zip(seqs) {
        if item.kind == "usage_recorded" {
            has_usage = true;
            continue;
        }
        has_non_usage = true;
        if let Some(payload) = item.delegated_payload {
            let notification = json!({
                "seq": local_seq,
                "session_id": session_id,
                "kind": item.kind,
                "payload": payload,
                "replayed": true,
            });
            store.emit(topics::SESSION_EVENT, notification).await?;
        } else {
            last_summary = Some((local_seq, item.kind));
        }
    }
    if has_non_usage {
        touch_session(store, session_id).await?;
    }
    if has_usage {
        store
            .emit(
                topics::USAGE_UPDATED,
                json!({"session_id": session_id, "replayed": true}),
            )
            .await?;
    }
    if let Some((local_seq, kind)) = last_summary {
        let summary = json!({
            "seq": local_seq,
            "session_id": session_id,
            "kind": kind,
            "payload": Value::Null,
            "replayed": true,
        });
        store.emit(topics::SESSION_EVENT, summary).await?;
    }
    Ok(json!(last_remote))
}

async fn project_sequential_fallback<S: Store + Sync>(
    store: &S,
    source: &str,
    session_id: &str,
    events: Vec<SessionEvent>,
    mut cursor: u64,
) -> Result<Value, Fault> {
    for event in events {
        let next = project(
            store,
            RemoteEventReq {
                live: false,
                source: source.to_owned(),
                session_id: session_id.to_owned(),
                event: Some(event),
            },
        )
        .await?
        .as_u64()
        .unwrap_or(cursor);
        cursor = next;
    }
    Ok(json!(cursor))
}

async fn emit_projected<S: Store + Sync>(
    store: &S,
    event: &SessionEvent,
    touch: bool,
    replayed: bool,
) -> Result<(), Fault> {
    if event.kind == "usage_recorded" {
        store
            .emit(
                topics::USAGE_UPDATED,
                json!({"session_id":event.session_id,"replayed":true}),
            )
            .await?;
    } else {
        if touch {
            touch_session(store, &event.session_id).await?;
        }
        let mut notification = codec::encode(event)?;
        notification["replayed"] = Value::Bool(replayed);
        store.emit(topics::SESSION_EVENT, notification).await?;
    }
    Ok(())
}

fn projection(event: &SessionEvent) -> Result<LogAppendReq, Fault> {
    if event.kind == "usage_recorded" {
        let record: UsageRecord = serde_json::from_value(event.payload.clone())?;
        if record.session_id != event.session_id {
            return Err(Fault::new(
                "remote_usage",
                "Usage belongs to another session",
            ));
        }
        return Ok(LogAppendReq {
            stream: REMOTE_USAGE_STREAM.to_owned(),
            data: codec::encode(&record)?,
        });
    }
    Ok(LogAppendReq {
        stream: codec::stream(&event.session_id),
        data: codec::event_record(&event.kind, &event.payload),
    })
}

fn projection_owned(event: SessionEvent) -> Result<LogAppendReq, Fault> {
    if event.kind == "usage_recorded" {
        let record: UsageRecord = serde_json::from_value(event.payload)?;
        if record.session_id != event.session_id {
            return Err(Fault::new(
                "remote_usage",
                "Usage belongs to another session",
            ));
        }
        return Ok(LogAppendReq {
            stream: REMOTE_USAGE_STREAM.to_owned(),
            data: codec::encode(&record)?,
        });
    }
    Ok(LogAppendReq {
        stream: codec::stream(&event.session_id),
        data: codec::event_record_owned(&event.kind, event.payload),
    })
}

#[derive(serde::Deserialize)]
pub(crate) struct Window {
    source: String,
    session_id: String,
    events: Vec<SessionEvent>,
    expected_head: Option<u64>,
    before_seq: Option<u64>,
}

impl Window {
    fn validate(&self, tail: bool) -> Result<u64, Fault> {
        let bad = || Fault::new("remote_event", "Invalid remote window");
        let last = self.events.last().ok_or_else(bad)?.seq;
        if self
            .events
            .iter()
            .any(|e| e.session_id != self.session_id || e.seq == 0)
            || self
                .events
                .windows(2)
                .any(|p| p[0].seq.checked_add(1) != Some(p[1].seq))
            || (tail && self.expected_head.is_some_and(|h| last < h))
            || (!tail && self.before_seq.is_none_or(|b| last >= b))
        {
            return Err(bad());
        }
        Ok(last)
    }
}

pub(crate) async fn window<S: Store + Sync>(
    store: &S,
    req: Window,
    tail: bool,
) -> Result<Value, Fault> {
    use nacho_contracts::storage::{LogComparePutBatchReq, LogPutEntry};
    let key = json!([req.source, req.session_id]).to_string();
    let cursor = store
        .kv_get(CURSORS, &key)
        .await?
        .and_then(|v| v.as_u64())
        .unwrap_or_default();
    let stream = codec::stream(&req.session_id);
    if tail && cursor > 0 {
        let floor = store
            .log_read(&stream, 0, Some(1))
            .await?
            .first()
            .map_or(0, |e| e.seq);
        return Ok(json!({"seeded":false,"cursor":cursor,"floor":floor}));
    }
    if !tail && cursor == 0 {
        return Err(Fault::new("remote_event", "Missing cursor"));
    }
    let last = req.validate(tail)?;
    let checkpoint = tail.then(|| KvComparePutReq {
        write: KvPutReq {
            namespace: CURSORS.into(),
            key: key.clone(),
            value: json!(last),
        },
        expected: None,
    });
    let entries = req
        .events
        .iter()
        .map(|e| LogPutEntry {
            seq: e.seq,
            data: codec::event_record(&e.kind, &e.payload),
        })
        .collect();
    let out = store
        .log_compare_put_batch(&LogComparePutBatchReq {
            checkpoint,
            stream,
            entries,
        })
        .await?;
    if !out.matched {
        let cursor = store.kv_get(CURSORS, &key).await?;
        return Ok(json!({"seeded":false,"cursor":cursor,"floor":out.floor}));
    }
    notify_window(store, &req, tail, last).await?;
    if tail {
        Ok(json!({"seeded":true,"cursor":last,"floor":out.floor}))
    } else {
        Ok(json!({"inserted":out.inserted,"floor":out.floor}))
    }
}

async fn notify_window<S: Store + Sync>(
    store: &S,
    req: &Window,
    tail: bool,
    last: u64,
) -> Result<(), Fault> {
    let mut usage = false;
    for event in req.events.iter().filter(|_| tail) {
        match event.kind.as_str() {
            "usage_recorded" => {
                if let Ok(item) = projection(event) {
                    let _ = store.log_append(&item.stream, item.data).await;
                    usage = true;
                }
            }
            "delegated_task_updated" => emit_projected(store, event, false, true).await?,
            _ => {}
        }
    }
    if usage {
        store
            .emit(
                topics::USAGE_UPDATED,
                json!({"session_id":req.session_id,"replayed":true}),
            )
            .await?;
    }
    let summary = json!({
        "session_id": req.session_id, "seq": last, "kind": "history",
        "payload": null, "replayed": true
    });
    store.emit(topics::SESSION_EVENT, summary).await
}
