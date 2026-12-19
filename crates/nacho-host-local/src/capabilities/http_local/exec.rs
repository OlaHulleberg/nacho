use super::*;

#[derive(serde::Deserialize)]
pub(super) struct Chunk {
    pub session_id: Option<String>,
    call_id: Option<String>,
    stream: Option<String>,
    pub chunk: String,
    backend: Option<String>,
}

pub(super) type Pending = BTreeMap<Option<String>, Chunk>;

pub(super) fn push(tracker: &mut StreamTracker, sid: String, output: Chunk) {
    let drafts = tracker.exec_drafts.entry(sid.clone()).or_default();
    let draft = drafts.entry(output.call_id.as_deref());
    draft.text.push_str(&output.chunk);
    trim_head(&mut draft.text, MAX_EXEC_STREAM_BYTES);
    if output.backend.is_some() {
        draft.backend.clone_from(&output.backend);
    }
    tracker
        .pending_exec
        .entry(sid)
        .or_default()
        .entry(output.call_id.clone())
        .and_modify(|pending| {
            pending.chunk.push_str(&output.chunk);
            pending.backend.clone_from(&draft.backend);
        })
        .or_insert(output);
}

pub(super) fn stored(tracker: &StreamTracker, sid: &str) -> Option<Value> {
    tracker
        .exec_drafts
        .get(sid)
        .filter(|drafts| !drafts.primary.text.is_empty())
        .map(|drafts| json!(drafts))
}

pub(super) async fn clear(
    ctx: &Context,
    tracker: &mut StreamTracker,
    event: &SessionEvent,
) -> Result<(), KernelError> {
    let sid = &event.session_id;
    if matches!(event.kind.as_str(), "tool_call" | "tool_result") {
        let id = event.payload["call_id"].as_str();
        if let Some(drafts) = tracker.exec_drafts.get_mut(sid) {
            drafts.remove(None);
            drafts.remove(id);
        }
        if let Some(pending) = tracker.pending_exec.get_mut(sid) {
            pending.retain(|key, _| key.is_some() && key.as_deref() != id);
        }
    } else {
        tracker.exec_drafts.remove(sid);
        tracker.pending_exec.remove(sid);
    }
    snapshot::write(ctx, EXEC_STREAM_NS, sid, stored(tracker, sid)).await
}

pub(super) async fn flush(ctx: &Context, tracker: &mut StreamTracker) {
    let pending = std::mem::take(&mut tracker.pending_exec);
    tracker.last_flush = Instant::now();
    for (sid, chunks) in pending {
        if chunks.is_empty() {
            continue;
        }
        let _ = snapshot::write(ctx, EXEC_STREAM_NS, &sid, stored(tracker, &sid)).await;
        for output in chunks.into_values() {
            let event = json!({
                "session_id": &sid,
                "call_id": output.call_id,
                "stream": output.stream.as_deref().unwrap_or("stdout"),
                "chunk": output.chunk,
                "backend": output.backend,
            });
            if let Ok(payload) = Payload::json(&event) {
                let _ = ctx.emit(topics::EXEC_OUTPUT, payload).await;
            }
        }
        if let Ok(payload) = Payload::json(&json!({ "kind": "exec_stream", "session_id": &sid })) {
            let _ = ctx.emit(topics::UI_UPDATED, payload).await;
        }
    }
}
