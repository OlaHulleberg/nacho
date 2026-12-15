use std::collections::BTreeMap;

use serde_json::{Value, json};
use tokio::sync::broadcast;

pub struct LiveTurn {
    pub seq: u64,
    pub draft: String,
    pub tx: broadcast::Sender<Value>,
}

#[derive(Default)]
pub struct TurnStore {
    pub events: BTreeMap<String, Vec<Value>>,
    pub live: BTreeMap<String, LiveTurn>,
    pub workspace_uploads: Vec<(String, Value)>,
    pub chunk_delay_ms: u64,
    pub reply_chunks: Vec<String>,
}

impl TurnStore {
    pub fn with_defaults() -> Self {
        Self {
            events: BTreeMap::new(),
            live: BTreeMap::new(),
            workspace_uploads: Vec::new(),
            chunk_delay_ms: 40,
            reply_chunks: vec![
                "Mock cloud response ".to_owned(),
                "streaming cleanly ".to_owned(),
                "without interruption.".to_owned(),
            ],
        }
    }

    pub fn append_event(&mut self, session_id: &str, kind: &str, payload: Value) -> Value {
        let list = self.events.entry(session_id.to_owned()).or_default();
        let seq = u64::try_from(list.len() + 1).unwrap_or(1);
        let event = json!({
            "session_id": session_id,
            "seq": seq,
            "kind": kind,
            "payload": payload,
        });
        list.push(event.clone());
        event
    }

    pub fn events_after(&self, session_id: &str, after_seq: u64, limit: usize) -> Value {
        let all = self.events.get(session_id);
        let mut out = Vec::new();
        let mut has_more = false;
        if let Some(list) = all {
            for ev in list {
                let seq = ev["seq"].as_u64().unwrap_or(0);
                if seq > after_seq {
                    if out.len() < limit {
                        out.push(ev.clone());
                    } else {
                        has_more = true;
                        break;
                    }
                }
            }
        }
        json!({ "events": out, "has_more": has_more })
    }

    pub fn last_seq(&self, session_id: &str) -> u64 {
        self.events
            .get(session_id)
            .and_then(|list| list.last())
            .and_then(|ev| ev["seq"].as_u64())
            .unwrap_or(0)
    }

    pub fn begin_live(&mut self, session_id: &str, seq: u64) -> broadcast::Sender<Value> {
        let (tx, _) = broadcast::channel(64);
        self.live.insert(
            session_id.to_owned(),
            LiveTurn {
                seq,
                draft: String::new(),
                tx: tx.clone(),
            },
        );
        tx
    }

    pub fn append_draft(&mut self, session_id: &str, delta: &str) {
        if let Some(live) = self.live.get_mut(session_id) {
            live.draft.push_str(delta);
        }
    }

    pub fn finish_live(&mut self, session_id: &str) {
        self.live.remove(session_id);
    }

    pub fn subscribe_live(
        &self,
        session_id: &str,
    ) -> Option<(u64, String, broadcast::Receiver<Value>)> {
        let live = self.live.get(session_id)?;
        Some((live.seq, live.draft.clone(), live.tx.subscribe()))
    }
}

pub fn sse_line(value: &Value) -> String {
    format!("data: {value}\n\n")
}
