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
    let appends = todo
        .iter()
        .map(projection)
        .collect::<Result<Vec<_>, _>>()?;
    let checkpoint = KvComparePutReq {
        write: KvPutReq {
            namespace: CURSORS.to_owned(),
            key: key.clone(),
            value: json!(last_remote),
        },
        expected: current,
    };
    match store
        .log_compare_append_batch(LogCompareAppendBatchReq {
            checkpoint,
            appends,
        })
        .await
    {
        Ok(seqs) if seqs.len() == todo.len() => {
            finish_batch(store, &req.session_id, todo, seqs, last_remote).await
        }
        Ok(_) => Ok(store.kv_get(CURSORS, &key).await?.unwrap_or(json!(0))),
        Err(err) if err.code == "unknown_method" => {
            project_sequential_fallback(store, &req.source, &req.session_id, todo, cursor).await
        }
        Err(err) => Err(err),
    }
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
    events: Vec<SessionEvent>,
    seqs: Vec<u64>,
    last_remote: u64,
) -> Result<Value, Fault> {
    if events.iter().any(|ev| ev.kind != "usage_recorded") {
        touch_session(store, session_id).await?;
    }
    for (mut event, local_seq) in events.into_iter().zip(seqs) {
        event.seq = local_seq;
        emit_projected(store, &event, false, true).await?;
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
