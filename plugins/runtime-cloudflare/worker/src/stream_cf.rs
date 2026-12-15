use std::collections::{BTreeMap, btree_map::Entry};
use std::sync::{Arc, Mutex, MutexGuard};

use futures_channel::mpsc::{self, Receiver, Sender};
use serde::Serialize;
use serde_json::{Value, json};

#[cfg(target_arch = "wasm32")]
mod bridge;
#[cfg(target_arch = "wasm32")]
pub use bridge::CfStreamBridgePlugin;
#[cfg(test)]
mod tests;

const CAPACITY: usize = 256;
const MAX_EXEC_BYTES: usize = 16_384;
pub type SseChunk = Result<Vec<u8>, worker::Error>;

#[derive(Default, Serialize)]
struct ExecDraft {
    text: String,
    backend: Option<String>,
}

#[derive(Default)]
struct ActiveRun {
    identity: Arc<()>,
    root_seq: u64,
    has_child_events: bool,
    status: Value,
    drafts: BTreeMap<String, String>,
    exec_drafts: BTreeMap<String, ExecDraft>,
    sinks: Vec<Sender<SseChunk>>,
}

#[derive(Clone, Copy)]
pub struct DoneMeta {
    pub seq: u64,
    pub has_children: bool,
}

impl ActiveRun {
    fn subscribe(&mut self, snapshot: bool) -> Option<Receiver<SseChunk>> {
        let (mut tx, rx) = mpsc::channel(CAPACITY - 1);
        if snapshot {
            let frame = json!({
                "type":"snapshot", "seq":self.root_seq, "status":self.status,
                "drafts":self.drafts, "exec_drafts":self.exec_drafts,
            });
            tx.try_send(Ok(sse_frame(&frame))).ok()?;
        }
        self.sinks.retain(|tx| !tx.is_closed());
        self.sinks.push(tx);
        Some(rx)
    }

    fn send(&mut self, frame: &Value) {
        if self.sinks.is_empty() {
            return;
        }
        let bytes = sse_frame(frame);
        if self.sinks.len() == 1 {
            if self.sinks[0].try_send(Ok(bytes)).is_err() {
                self.sinks.clear();
            }
            return;
        }
        self.sinks
            .retain_mut(|tx| tx.try_send(Ok(bytes.clone())).is_ok());
    }
}

#[derive(Clone, Default)]
pub struct StreamHub {
    active_runs: Arc<Mutex<BTreeMap<String, ActiveRun>>>,
}

pub struct ActiveTurnGuard {
    hub: StreamHub,
    session_id: String,
    identity: Arc<()>,
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        let mut runs = self.hub.runs();
        if runs
            .get(&self.session_id)
            .is_some_and(|run| Arc::ptr_eq(&run.identity, &self.identity))
        {
            runs.remove(&self.session_id);
        }
    }
}

impl StreamHub {
    fn runs(&self) -> MutexGuard<'_, BTreeMap<String, ActiveRun>> {
        self.active_runs
            .lock()
            .unwrap_or_else(|err| err.into_inner())
    }

    pub fn try_begin_turn(
        &self,
        session_id: &str,
        initial_root_seq: u64,
    ) -> Option<ActiveTurnGuard> {
        let mut runs = self.runs();
        let Entry::Vacant(slot) = runs.entry(session_id.to_owned()) else {
            return None;
        };
        let run = slot.insert(ActiveRun {
            root_seq: initial_root_seq,
            status: json!({"session_id":session_id,"running":true,"step":0,"detail":null}),
            ..ActiveRun::default()
        });
        Some(ActiveTurnGuard {
            hub: self.clone(),
            session_id: session_id.to_owned(),
            identity: run.identity.clone(),
        })
    }

    pub fn is_root_session(&self, session_id: &str) -> bool {
        self.runs().contains_key(session_id)
    }

    pub fn attach(&self, session_id: &str) -> Option<Receiver<SseChunk>> {
        self.runs().get_mut(session_id)?.subscribe(true)
    }

    pub fn open(&self, session_id: &str) -> Option<Receiver<SseChunk>> {
        self.runs().get_mut(session_id)?.subscribe(false)
    }

    pub fn finish_turn(&self, session_id: &str, terminal: &Value) {
        if let Some(mut run) = self.runs().remove(session_id) {
            run.send(terminal);
        }
    }

    pub fn finish_turn_with_meta(&self, session_id: &str, mut terminal: Value, meta: DoneMeta) {
        if let Some(mut run) = self.runs().remove(session_id) {
            if terminal.get("type").and_then(Value::as_str) == Some("done")
                && let Some(obj) = terminal.as_object_mut()
            {
                obj.insert("seq".into(), json!(meta.seq.max(run.root_seq)));
                obj.insert(
                    "has_children".into(),
                    json!(run.has_child_events || meta.has_children),
                );
            }
            run.send(&terminal);
        }
    }

    pub fn broadcast_status(&self, sid: &str, status: Value) {
        if let Some(run) = self.runs().get_mut(sid) {
            run.status = status;
            run.send(&json!({"type":"status","status":run.status}));
        }
    }

    fn broadcast(&self, sid: &str, frame: Value, update: impl Fn(&mut ActiveRun, bool)) {
        let mut runs = self.runs();
        if let Some(run) = runs.get_mut(sid) {
            update(run, true);
            run.send(&frame);
        } else {
            for run in runs.values_mut() {
                update(run, false);
                run.send(&frame);
            }
        }
    }

    pub fn broadcast_delta(&self, sid: &str, delta: &str) {
        let frame = json!({"type":"delta", "session_id":sid, "delta":delta});
        self.broadcast(sid, frame, |run, _| {
            run.drafts
                .entry(sid.to_owned())
                .or_default()
                .push_str(delta);
        });
    }

    pub fn broadcast_exec(&self, sid: &str, stream: &str, chunk: &str, backend: Option<&str>) {
        let frame = json!({
            "type":"exec_output","session_id":sid,"stream":stream,"chunk":chunk,"backend":backend
        });
        self.broadcast(sid, frame, |run, _| {
            let draft = run.exec_drafts.entry(sid.to_owned()).or_default();
            draft.text.push_str(chunk);
            if draft.text.len() > MAX_EXEC_BYTES {
                let start = draft
                    .text
                    .ceil_char_boundary(draft.text.len() - MAX_EXEC_BYTES);
                draft.text.drain(..start);
            }
            if let Some(name) = backend {
                draft.backend = Some(name.to_owned());
            }
        });
    }

    pub fn broadcast_event(&self, sid: &str, event: &Value) {
        let frame = json!({"type":"event","event":event});
        self.broadcast(sid, frame, |run, root| {
            if root {
                if let Some(seq) = event["seq"].as_u64() {
                    run.root_seq = run.root_seq.max(seq);
                }
            } else {
                run.has_child_events = true;
            }
            if event["kind"] != "usage_recorded" {
                run.drafts.remove(sid);
                run.exec_drafts.remove(sid);
            }
        });
    }
}

pub fn sse_frame(value: &Value) -> Vec<u8> {
    format!("data: {value}\n\n").into_bytes()
}
