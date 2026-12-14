use nacho_contracts::session::{RemoteEventReq, SessionEvent};
use nacho_contracts::storage::{KvComparePutReq, KvPutReq, LogAppendReq, LogCompareAppendReq};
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
    if event.kind == "usage_recorded" {
        store
            .emit(
                topics::USAGE_UPDATED,
                json!({"session_id":event.session_id,"replayed":true}),
            )
            .await?;
    } else {
        touch_session(store, &event.session_id).await?;
        let mut notification = codec::encode(&event)?;
        notification["replayed"] = Value::Bool(true);
        store.emit(topics::SESSION_EVENT, notification).await?;
    }
    Ok(json!(remote_seq))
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
