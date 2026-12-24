use std::collections::HashSet;

use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

use crate::cli_stream::StreamCollector;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Phase {
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl Phase {
    pub fn emit(self, tx: &UnboundedSender<Value>) {
        let kind = match self {
            Self::Running => {
                let _ = tx.send(json!({"type":"status","detail":"Compacting context..."}));
                return;
            }
            Self::Completed => "compacted",
            Self::Failed => "compaction_failed",
            Self::Cancelled => "compaction_cancelled",
        };
        let _ = tx.send(json!({"type":kind}));
        let _ = tx.send(json!({"type":"status","detail":"Thinking..."}));
    }
}

#[derive(Default)]
pub(crate) struct Boundaries {
    finished: HashSet<String>,
    paired: Option<Signal>,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Signal {
    Boundary,
    Status,
}

impl Boundaries {
    fn fresh(&mut self, id: Option<&str>) -> bool {
        id.is_none_or(|id| self.finished.insert(id.to_owned()))
    }

    fn completed(&mut self, signal: Signal, id: Option<&str>) -> bool {
        if !self.fresh(id) {
            return false;
        }
        if self.paired.take().is_some_and(|prev| prev != signal) {
            return false;
        }
        self.paired = Some(signal);
        true
    }
}

impl StreamCollector {
    pub fn start_compaction(&mut self, tx: &UnboundedSender<Value>) {
        self.boundaries.paired = None;
        self.flush_segment(tx);
        Phase::Running.emit(tx);
    }

    pub fn compacted(&mut self, tx: &UnboundedSender<Value>, signal: Signal, id: Option<&str>) {
        if self.boundaries.completed(signal, id) {
            self.flush_segment(tx);
            self.streamed_partial = false;
            self.last_context_used = None;
            Phase::Completed.emit(tx);
        }
    }

    pub fn system_message(&mut self, val: &Value, tx: &UnboundedSender<Value>) {
        if !val["parent_tool_use_id"].is_null() || !val["agent_id"].is_null() {
            return;
        }
        let id = val["uuid"].as_str();
        match val["subtype"].as_str() {
            Some("compact_boundary") => self.compacted(tx, Signal::Boundary, id),
            Some("status") if val["status"] == "compacting" => self.start_compaction(tx),
            Some("status") if val["compact_result"] == "success" => {
                self.compacted(tx, Signal::Status, id);
            }
            Some("status") if val["compact_result"] == "failed" && self.boundaries.fresh(id) => {
                self.flush_segment(tx);
                Phase::Failed.emit(tx);
            }
            _ => {}
        }
    }
}

#[derive(Default)]
pub(crate) struct Updates {
    running: HashSet<String>,
    finished: HashSet<String>,
}

impl Updates {
    pub fn observe(&mut self, update: &Value) -> Option<Phase> {
        let id = update["compactionId"].as_str().filter(|s| !s.is_empty())?;
        if self.finished.contains(id) {
            return None;
        }
        let phase = match update["status"].as_str() {
            _ if update["sessionUpdate"] == "compaction_summary_chunk" => Phase::Running,
            Some("in_progress") => Phase::Running,
            Some("completed") => Phase::Completed,
            Some("failed") => Phase::Failed,
            Some("cancelled") => Phase::Cancelled,
            _ => return None,
        };
        if phase == Phase::Running {
            return self.running.insert(id.to_owned()).then_some(phase);
        }
        self.running.remove(id);
        self.finished.insert(id.to_owned());
        Some(phase)
    }
}
