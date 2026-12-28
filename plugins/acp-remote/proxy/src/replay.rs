use std::collections::{BTreeMap, VecDeque};

use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use crate::operations::Operations;

const MAX_FRAMES: usize = 4096;
const MAX_REPLAY_BYTES: usize = 2 * 1024 * 1024;

pub type Sender = watch::Sender<History>;
pub type Reader = watch::Receiver<History>;

#[derive(Default)]
pub struct History {
    bytes: usize,
    entries: VecDeque<(usize, Value)>,
    gap: Option<Value>,
    terminal: Option<Value>,
}

impl History {
    pub fn push(&mut self, frame: Value) {
        let bytes = frame.to_string().len();
        self.entries.push_back((bytes, frame));
        self.bytes += bytes;
        while self.bytes > MAX_REPLAY_BYTES || self.entries.len() > MAX_FRAMES {
            let Some((size, dropped)) = self.entries.pop_front() else {
                break;
            };
            self.bytes -= size;
            self.gap = Some(
                json!({"type":"activity","kind":"stream_gap","event_kind":"agent_activity",
                "turn_id":dropped["turn_id"],"operation_id":dropped["operation_id"],"seq":dropped["seq"],
                "data":{"through":dropped["seq"],"message":"Earlier activity was not retained."}}),
            );
        }
    }

    pub fn finish(&mut self, terminal: Value) {
        self.terminal = Some(terminal);
    }

    pub fn frames(&self) -> Vec<Value> {
        self.gap
            .iter()
            .chain(self.entries.iter().map(|(_, v)| v))
            .cloned()
            .collect()
    }

    fn read_from(&self, after: &mut u64, tx: &mpsc::UnboundedSender<Value>) -> bool {
        let pending = self
            .entries
            .iter()
            .rev()
            .take_while(|(_, v)| v["seq"].as_u64() > Some(*after))
            .count();
        if let Some(gap) = &self.gap
            && gap["seq"].as_u64() > Some(*after)
        {
            *after = gap["seq"].as_u64().unwrap_or(*after);
            let _ = tx.send(gap.clone());
        }
        for (_, frame) in self.entries.iter().skip(self.entries.len() - pending) {
            *after = frame["seq"].as_u64().unwrap_or(*after);
            if tx.send(frame.clone()).is_err() {
                return true;
            }
        }
        if let Some(frame) = &self.terminal {
            let _ = tx.send(frame.clone());
            return true;
        }
        false
    }
}

pub async fn follow(mut rx: Reader, tx: mpsc::UnboundedSender<Value>, include_events: bool) {
    let mut after = if include_events { 0 } else { u64::MAX };
    loop {
        if rx.borrow_and_update().read_from(&mut after, &tx) {
            return;
        }
        tokio::select! {
            _ = tx.closed() => return,
            changed = rx.changed() => {
                if changed.is_err() {
                    let frames = rx.borrow().frames();
                    let _ = tx.send(restore(crate::operations::interrupted(),&frames));
                    return;
                }
            },
        }
    }
}

#[derive(Default)]
pub struct Draft {
    text: String,
    started: bool,
}

impl Draft {
    fn record(&mut self, frame: &Value) {
        match frame["type"].as_str() {
            Some("delta") => self
                .text
                .push_str(frame["text"].as_str().unwrap_or_default()),
            Some("assistant_snapshot") => {
                self.text = frame["text"].as_str().unwrap_or_default().into()
            }
            Some("assistant_segment") => self.text.clear(),
            Some("input_delivery" | "tool_call" | "tool_update" | "tool_result" | "usage") => {}
            _ => return,
        }
        self.started = true;
    }

    pub fn finish(self, outcome: crate::turn::Outcome) -> crate::turn::Outcome {
        match outcome {
            Err(message) if message == "turn cancelled" => {
                Ok(crate::turn::Reply::from_reason(self.text, "cancelled"))
            }
            Err(message) if self.started => {
                Ok(crate::turn::Reply::interrupted(self.text, &message))
            }
            other => other,
        }
    }
}

pub fn restore(frame: Value, frames: &[Value]) -> Value {
    if frame["type"] != "error" || !frame["stop_reason"].is_null() || frames.is_empty() {
        return frame;
    }
    let mut draft = Draft::default();
    for entry in frames {
        draft.record(entry);
    }
    if !draft.started {
        return frame;
    }
    let message = frame["message"].as_str().unwrap_or("Turn interrupted");
    let mut restored = crate::turn::Reply::interrupted(draft.text, message).frame();
    for key in ["operation_id", "turn_id", "external_session_id"] {
        if let Some(value) = frame
            .get(key)
            .or_else(|| frames.iter().rev().find_map(|e| e.get(key)))
        {
            restored[key] = value.clone();
        }
    }
    restored
}

pub struct Forwarder {
    operation: Option<(String, Sender)>,
    journal: Operations,
    turn: u64,
    server: Option<String>,
    sequence: u64,
    summary: String,
    summary_id: Value,
    unknown: BTreeMap<String, u64>,
    saved: std::time::Instant,
}

impl Forwarder {
    pub fn new(
        operation: Option<(String, Sender)>,
        journal: Operations,
        req: &nacho_contracts::acp_remote::AcpProxyTurnReq,
    ) -> Self {
        Self {
            operation,
            journal,
            turn: req.turn_id,
            server: req.mcp.as_ref().map(|m| m.server_name.clone()),
            sequence: 0,
            summary: String::new(),
            summary_id: Value::Null,
            unknown: BTreeMap::new(),
            saved: std::time::Instant::now(),
        }
    }

    pub async fn run(
        mut self,
        mut rx: mpsc::UnboundedReceiver<Value>,
        activity: watch::Sender<u64>,
        tx: mpsc::UnboundedSender<Value>,
    ) -> Draft {
        let mut draft = Draft::default();
        let mut dirty = false;
        loop {
            let mut frame = tokio::select! {
                frame=rx.recv()=>match frame {Some(frame)=>frame,None=>break},
                _=tokio::time::sleep(std::time::Duration::from_secs(2)),if dirty=>{
                    self.persist().await;
                    dirty=false;
                    continue;
                }
            };
            if !self.accept(&frame, &tx) {
                continue;
            }
            self.annotate(&mut frame);
            let first = !draft.started;
            draft.record(&frame);
            let persist = (first && draft.started)
                || (frame["type"] == "tool_result" && frame["ok"] == false)
                || matches!(
                    frame["type"].as_str(),
                    Some("input_delivery" | "assistant_segment" | "usage" | "context_updated")
                );
            dirty = self.operation.is_some();
            self.forward(&tx, frame);
            let _ = activity.send(self.sequence);
            if persist || self.saved.elapsed().as_secs() >= 2 {
                self.persist().await;
                dirty = false;
            }
        }
        self.flush(&tx);
        for (name, count) in std::mem::take(&mut self.unknown) {
            self.forward(
                &tx,
                json!({"type":"activity","event_kind":"agent_activity",
                "kind":"unhandled","data":{"name":name,"count":count}}),
            );
        }
        draft
    }

    fn accept(&mut self, frame: &Value, tx: &mpsc::UnboundedSender<Value>) -> bool {
        if frame["type"] == "activity" && frame["kind"] == "unhandled" {
            if let Some(name) = frame["data"]["name"].as_str() {
                *self.unknown.entry(name.into()).or_default() += 1;
            }
            return false;
        }
        let kind = frame["type"].as_str().unwrap_or_default();
        if kind == "thinking" {
            if frame["kind"] == "raw" {
                return false;
            }
            if self.summary_id != frame["item_id"] {
                self.flush(tx);
                self.summary_id = frame["item_id"].clone();
            }
            self.summary
                .push_str(frame["detail"].as_str().unwrap_or_default());
        } else if matches!(
            kind,
            "status"
                | "assistant_segment"
                | "assistant_snapshot"
                | "delta"
                | "tool_call"
                | "tool_result"
        ) {
            self.flush(tx);
        }
        true
    }

    async fn persist(&mut self) {
        if let Some((id, stream)) = &self.operation {
            let frames = stream.borrow().frames();
            self.journal.save(id.clone(), frames).await;
        }
        self.saved = std::time::Instant::now();
    }

    fn flush(&mut self, tx: &mpsc::UnboundedSender<Value>) {
        let text = std::mem::take(&mut self.summary);
        if !text.trim().is_empty() {
            self.forward(tx,json!({"type":"reasoning_summary","event_kind":"reasoning_summary","item_id":self.summary_id,"content":text}));
        }
    }

    fn annotate(&self, frame: &mut Value) {
        match frame["type"].as_str() {
            Some("assistant_segment") => {
                frame["role"] = json!("assistant");
                frame["content"] = frame["text"].clone();
                frame["event_kind"] = json!("assistant_message");
            }
            Some("activity") => frame["event_kind"] = json!("agent_activity"),
            Some(
                "context_updated" | "compacted" | "compaction_failed" | "compaction_cancelled",
            ) => {
                frame["event_kind"] = frame["type"].clone();
            }
            Some("tool_call" | "tool_update" | "tool_result") => {
                if let Some(server) = &self.server
                    && is_bound_tool(frame, server)
                {
                    frame["source"] = json!("session_mcp");
                } else {
                    frame["event_kind"] = frame["type"].clone();
                    frame["source"] = json!("external");
                }
            }
            _ => {}
        }
    }

    fn forward(&mut self, tx: &mpsc::UnboundedSender<Value>, mut frame: Value) {
        self.sequence += 1;
        frame["seq"] = json!(self.sequence);
        frame["turn_id"] = json!(self.turn);
        if let Some((id, stream)) = &self.operation {
            frame["operation_id"] = json!(id);
            stream.send_modify(|history| history.push(frame.clone()));
        }
        let _ = tx.send(frame);
    }
}

pub(crate) fn is_bound_tool(frame: &Value, server: &str) -> bool {
    if let Some(source) = frame["server"].as_str() {
        return source == server;
    }
    if [
        &frame["arguments"]["ServerName"],
        &frame["arguments"]["serverName"],
        &frame["arguments"]["server_name"],
        &frame["arguments"]["server"],
        &frame["metadata"]["ServerName"],
        &frame["metadata"]["serverName"],
        &frame["metadata"]["server_name"],
        &frame["metadata"]["server"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .any(|source| source == server)
    {
        return true;
    }
    let prefixes = [
        format!("mcp__{server}__"),
        format!("mcp_{server}."),
        format!("{server}_"),
        format!("{server}:"),
    ];
    [
        &frame["name"],
        &frame["tool"],
        &frame["arguments"]["toolName"],
        &frame["arguments"]["ToolName"],
        &frame["metadata"]["tool_name"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .any(|name| prefixes.iter().any(|p| name.starts_with(p)))
}
