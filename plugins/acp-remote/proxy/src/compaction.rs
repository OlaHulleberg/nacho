use std::collections::HashSet;

use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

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

impl Boundaries {
    pub(crate) fn start(&mut self) -> Phase {
        self.paired = None;
        Phase::Running
    }

    pub(crate) fn finish(&mut self, signal: Signal, id: Option<&str>) -> Option<Phase> {
        self.completed(signal, id).then_some(Phase::Completed)
    }

    pub(crate) fn system_message(&mut self, val: &Value) -> Option<Phase> {
        let id = val["uuid"].as_str();
        match val["subtype"].as_str() {
            Some("compact_boundary") => self.finish(Signal::Boundary, id),
            Some("status") if val["status"] == "compacting" => Some(self.start()),
            Some("status") if val["compact_result"] == "success" => self.finish(Signal::Status, id),
            Some("status") if val["compact_result"] == "failed" && self.fresh(id) => {
                Some(Phase::Failed)
            }
            _ => None,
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
