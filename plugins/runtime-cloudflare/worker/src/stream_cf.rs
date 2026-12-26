use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use futures_channel::mpsc::{self, Receiver, Sender};
use nacho_contracts::exec::ExecStreams;
use serde_json::{Value, json};

#[cfg(target_arch = "wasm32")]
mod bridge;
#[cfg(target_arch = "wasm32")]
pub use bridge::CfStreamBridgePlugin;
#[cfg(test)]
mod tests;

pub fn proxy_event_kind(value: &Value) -> Option<&str> {
    match value["event_kind"].as_str()? {
        kind @ ("assistant_message"
        | "context_updated"
        | "reasoning_summary"
        | "agent_activity"
        | "tool_call"
        | "tool_update"
        | "tool_result"
        | "compacted"
        | "compaction_failed"
        | "compaction_cancelled") => Some(kind),
        _ => None,
    }
}

const CAPACITY: usize = 256;
const MAX_EXEC_BYTES: usize = 16_384;
pub type SseChunk = Result<Vec<u8>, worker::Error>;

pub struct ExecChunk<'a> {
    pub call_id: Option<&'a str>,
    pub stream: &'a str,
    pub chunk: &'a str,
    pub backend: Option<&'a str>,
}

#[derive(Default)]
struct Channel {
    root_seq: u64,
    has_child_events: bool,
    status: Value,
    followups: BTreeMap<String, Value>,
    drafts: BTreeMap<String, String>,
    exec_drafts: BTreeMap<String, ExecStreams>,
    sinks: Vec<Sender<SseChunk>>,
}

impl Channel {
    fn seed_followups(&mut self, sid: &str, state: Value) {
        if self.followups.get(sid).and_then(|v| v["rev"].as_u64()) <= state["rev"].as_u64() {
            self.followups.insert(sid.into(), state);
        }
    }

    fn subscribe(&mut self, snapshot: bool, initial: Option<Value>) -> Option<Receiver<SseChunk>> {
        let (mut tx, rx) = mpsc::channel(CAPACITY - 1);
        if snapshot {
            let frame = json!({
                "type":"snapshot", "seq":self.root_seq, "status":self.status,
                "followups":self.followups,"drafts":self.drafts, "exec_drafts":self.exec_drafts,
            });
            tx.try_send(Ok(sse_frame(&frame))).ok()?;
        } else if let Some(frame) = initial {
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
            .retain_mut(|tx| try_send_frame(tx, &bytes));
    }

    fn apply_delta(&mut self, sid: &str, delta: &str, replace: bool) {
        if replace {
            self.drafts.remove(sid);
        }
        self.drafts
            .entry(sid.to_owned())
            .or_default()
            .push_str(delta);
    }

    fn apply_exec(&mut self, sid: &str, output: &ExecChunk<'_>) {
        let drafts = self.exec_drafts.entry(sid.to_owned()).or_default();
        let draft = drafts.entry(output.call_id);
        draft.text.push_str(output.chunk);
        if draft.text.len() > MAX_EXEC_BYTES {
            let start = draft
                .text
                .ceil_char_boundary(draft.text.len() - MAX_EXEC_BYTES);
            draft.text.drain(..start);
        }
        if let Some(name) = output.backend {
            draft.backend = Some(name.to_owned());
        }
    }

    fn apply_event(&mut self, sid: &str, event: &Value, is_root: bool) {
        if is_root {
            if let Some(seq) = event["seq"].as_u64() {
                self.root_seq = self.root_seq.max(seq);
            }
        } else {
            self.has_child_events = true;
        }
        if !matches!(
            event["kind"].as_str(),
            Some(
                "usage_recorded"
                    | "context_updated"
                    | "reasoning_summary"
                    | "agent_activity"
                    | "tool_update"
            )
        ) && !event["payload"]["parent_id"].is_string()
        {
            self.drafts.remove(sid);
            if matches!(event["kind"].as_str(), Some("tool_call" | "tool_result"))
                && let Some(drafts) = self.exec_drafts.get_mut(sid)
            {
                drafts.remove(None);
                drafts.remove(event["payload"]["call_id"].as_str());
                if !drafts.primary.text.is_empty() {
                    return;
                }
            }
            self.exec_drafts.remove(sid);
        }
    }
}

fn try_send_frame(tx: &mut Sender<SseChunk>, bytes: &[u8]) -> bool {
    tx.try_send(Ok(bytes.to_vec())).is_ok()
}

struct ActiveRun {
    identity: Arc<()>,
    root_id: String,
    channel: Channel,
}

#[derive(Default)]
struct HubState {
    runs: BTreeMap<String, ActiveRun>,
    passive: BTreeMap<String, Channel>,
    roots: BTreeMap<String, String>,
}

#[derive(Clone, Copy)]
pub struct DoneMeta {
    pub seq: u64,
    pub has_children: bool,
}

#[derive(Clone, Default)]
pub struct StreamHub {
    state: Arc<Mutex<HubState>>,
}

pub struct ActiveTurnGuard {
    hub: StreamHub,
    session_id: String,
    identity: Arc<()>,
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        let mut state = self.hub.state();
        if state
            .runs
            .get(&self.session_id)
            .is_some_and(|run| Arc::ptr_eq(&run.identity, &self.identity))
        {
            state.runs.remove(&self.session_id);
        }
    }
}

impl HubState {
    fn attach_channel(&mut self, session_id: &str) -> Option<&mut Channel> {
        if self.runs.contains_key(session_id) {
            return Some(&mut self.runs.get_mut(session_id)?.channel);
        }
        if !self.has_active_descendant(session_id) {
            return None;
        }
        if !self.passive.contains_key(session_id) {
            let (drafts, exec_drafts) = self.aggregate_descendants(session_id);
            let followups = self
                .runs
                .values()
                .filter(|run| run.root_id == session_id)
                .flat_map(|run| run.channel.followups.clone())
                .collect();
            self.passive.insert(
                session_id.to_owned(),
                Channel {
                    status: json!({"session_id":session_id,"running":false,"step":0,"detail":null}),
                    drafts,
                    followups,
                    exec_drafts,
                    ..Channel::default()
                },
            );
        }
        self.passive.get_mut(session_id)
    }

    fn resolve_root(&self, sid: &str) -> Option<String> {
        if let Some(run) = self.runs.get(sid) {
            return Some(run.root_id.clone());
        }
        self.roots.get(sid).cloned()
    }

    fn deliver_root(&mut self, root_id: &str, frame: &Value, update: impl FnOnce(&mut Channel)) {
        if let Some(run) = self.runs.get_mut(root_id) {
            update(&mut run.channel);
            run.channel.send(frame);
        } else if let Some(passive) = self.passive.get_mut(root_id) {
            update(passive);
            passive.send(frame);
        }
    }

    fn aggregate_descendants(
        &self,
        root_id: &str,
    ) -> (BTreeMap<String, String>, BTreeMap<String, ExecStreams>) {
        let mut drafts = BTreeMap::new();
        let mut exec_drafts = BTreeMap::new();
        for (sid, run) in &self.runs {
            if sid == root_id || run.root_id != root_id {
                continue;
            }
            drafts.extend(run.channel.drafts.clone());
            exec_drafts.extend(run.channel.exec_drafts.clone());
        }
        (drafts, exec_drafts)
    }

    fn has_active_descendant(&self, root_id: &str) -> bool {
        self.runs
            .iter()
            .any(|(sid, run)| sid != root_id && run.root_id == root_id)
    }
}

impl StreamHub {
    fn state(&self) -> MutexGuard<'_, HubState> {
        self.state
            .lock()
            .unwrap_or_else(|err| err.into_inner())
    }

    pub fn try_begin_turn(
        &self,
        session_id: &str,
        initial_root_seq: u64,
    ) -> Option<ActiveTurnGuard> {
        self.try_begin_logical_turn(session_id, session_id, initial_root_seq)
    }

    pub fn try_begin_logical_turn(
        &self,
        session_id: &str,
        root_id: &str,
        initial_root_seq: u64,
    ) -> Option<ActiveTurnGuard> {
        let mut state = self.state();
        if state.runs.contains_key(session_id) {
            return None;
        }
        let mut channel = Channel {
            root_seq: initial_root_seq,
            status: json!({"session_id":session_id,"running":true,"step":0,"detail":null}),
            ..Channel::default()
        };
        if let Some(passive) = state.passive.remove(session_id) {
            channel.followups = passive.followups;
            channel.sinks = passive.sinks;
            channel.drafts = passive.drafts;
            channel.exec_drafts = passive.exec_drafts;
        }
        state.roots.insert(session_id.to_owned(), root_id.to_owned());
        state
            .roots
            .entry(root_id.to_owned())
            .or_insert_with(|| root_id.to_owned());
        let identity = Arc::new(());
        state.runs.insert(
            session_id.to_owned(),
            ActiveRun {
                identity: identity.clone(),
                root_id: root_id.to_owned(),
                channel,
            },
        );
        Some(ActiveTurnGuard {
            hub: self.clone(),
            session_id: session_id.to_owned(),
            identity,
        })
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn live(&self, id: &str) -> (Option<String>, Option<ExecStreams>) {
        let state = self.state();
        let Some(run) = state.runs.get(id) else {
            return (None, None);
        };
        (run.channel.drafts.get(id).cloned(), run.channel.exec_drafts.get(id).cloned())
    }

    pub fn is_root_session(&self, session_id: &str) -> bool {
        self.state().runs.contains_key(session_id)
    }

    pub fn seed_followups(&self, sid: &str, state: Value) {
        if let Some(channel) = self.state().attach_channel(sid) {
            channel.seed_followups(sid, state);
        }
    }

    pub fn attach(&self, session_id: &str) -> Option<Receiver<SseChunk>> {
        self.state()
            .attach_channel(session_id)?
            .subscribe(true, None)
    }

    pub fn open_with_followups(
        &self,
        session_id: &str,
        initial: Option<Value>,
    ) -> Option<Receiver<SseChunk>> {
        let mut hub = self.state();
        let channel = &mut hub.runs.get_mut(session_id)?.channel;
        if let Some(state) = initial {
            channel.seed_followups(session_id, state);
        }
        let frame = channel
            .followups
            .get(session_id)
            .map(|state| json!({"type":"followups","session_id":session_id,"state":state}));
        channel.subscribe(false, frame)
    }

    pub fn finish_turn(&self, session_id: &str, terminal: &Value) {
        if let Some(mut run) = self.state().runs.remove(session_id) {
            run.channel.send(terminal);
        }
    }

    pub fn finish_turn_with_meta(&self, session_id: &str, mut terminal: Value, meta: DoneMeta) {
        if let Some(mut run) = self.state().runs.remove(session_id) {
            if terminal.get("type").and_then(Value::as_str) == Some("done")
                && let Some(obj) = terminal.as_object_mut()
            {
                obj.insert("seq".into(), json!(meta.seq.max(run.channel.root_seq)));
                obj.insert(
                    "has_children".into(),
                    json!(run.channel.has_child_events || meta.has_children),
                );
            }
            run.channel.send(&terminal);
        }
    }

    pub fn broadcast_followups(&self, sid: &str, root_id: Option<&str>, state: Value) {
        let mut hub = self.state();
        let frame = json!({"type":"followups","session_id":sid,"state":state});
        let update = |channel: &mut Channel| {
            channel.seed_followups(sid, state.clone());
        };
        hub.deliver_root(sid, &frame, update);
        let root = root_id.map(str::to_owned).or_else(|| hub.resolve_root(sid));
        if let Some(root) = root.filter(|id| id != sid) {
            hub.deliver_root(&root, &frame, update);
        }
    }

    pub fn broadcast_status(&self, sid: &str, status: Value) {
        if let Some(run) = self.state().runs.get_mut(sid) {
            run.channel.status = status;
            run.channel
                .send(&json!({"type":"status","status":run.channel.status}));
        }
    }

    pub fn broadcast_delta(&self, sid: &str, delta: &str) {
        self.broadcast_text(sid, delta, false);
    }

    pub fn broadcast_text(&self, sid: &str, delta: &str, replace: bool) {
        let frame = if replace {
            json!({"type":"assistant_snapshot","session_id":sid,"text":delta})
        } else {
            json!({"type":"delta", "session_id":sid, "delta":delta})
        };
        let mut state = self.state();
        let Some(root_id) = state.resolve_root(sid) else {
            for run in state.runs.values_mut() {
                run.channel.apply_delta(sid, delta, replace);
                run.channel.send(&frame);
            }
            for passive in state.passive.values_mut() {
                passive.apply_delta(sid, delta, replace);
                passive.send(&frame);
            }
            return;
        };
        let child_active = state.runs.contains_key(sid);
        if child_active && let Some(run) = state.runs.get_mut(sid) {
            run.channel.apply_delta(sid, delta, replace);
            run.channel.send(&frame);
        }
        if root_id != sid {
            state.deliver_root(&root_id, &frame, |channel| {
                channel.apply_delta(sid, delta, replace);
            });
        } else if !child_active && let Some(passive) = state.passive.get_mut(&root_id) {
            passive.apply_delta(sid, delta, replace);
            passive.send(&frame);
        }
    }

    pub fn broadcast_exec(&self, sid: &str, output: ExecChunk<'_>) {
        if output.chunk.is_empty() {
            return;
        }
        let frame = json!({
            "type":"exec_output","session_id":sid,"call_id":output.call_id,
            "stream":output.stream,"chunk":output.chunk,"backend":output.backend
        });
        let mut state = self.state();
        let Some(root_id) = state.resolve_root(sid) else {
            for run in state.runs.values_mut() {
                run.channel.apply_exec(sid, &output);
                run.channel.send(&frame);
            }
            for passive in state.passive.values_mut() {
                passive.apply_exec(sid, &output);
                passive.send(&frame);
            }
            return;
        };
        let child_active = state.runs.contains_key(sid);
        if child_active && let Some(run) = state.runs.get_mut(sid) {
            run.channel.apply_exec(sid, &output);
            run.channel.send(&frame);
        }
        if root_id != sid {
            state.deliver_root(&root_id, &frame, |channel| {
                channel.apply_exec(sid, &output);
            });
        } else if !child_active && let Some(passive) = state.passive.get_mut(&root_id) {
            passive.apply_exec(sid, &output);
            passive.send(&frame);
        }
    }

    pub fn broadcast_event(&self, sid: &str, event: &Value) {
        let frame = json!({"type":"event","event":event});
        let mut state = self.state();
        let Some(root_id) = state.resolve_root(sid) else {
            for run in state.runs.values_mut() {
                run.channel.apply_event(sid, event, false);
                run.channel.send(&frame);
            }
            for passive in state.passive.values_mut() {
                passive.apply_event(sid, event, false);
                passive.send(&frame);
            }
            return;
        };
        let child_active = state.runs.contains_key(sid);
        if child_active && let Some(run) = state.runs.get_mut(sid) {
            run.channel.apply_event(sid, event, true);
            run.channel.send(&frame);
        }
        if root_id != sid {
            state.deliver_root(&root_id, &frame, |channel| {
                channel.apply_event(sid, event, false);
            });
        } else if !child_active && let Some(passive) = state.passive.get_mut(&root_id) {
            passive.apply_event(sid, event, false);
            passive.send(&frame);
        }
    }
}

pub fn sse_frame(value: &Value) -> Vec<u8> {
    format!("data: {value}\n\n").into_bytes()
}
