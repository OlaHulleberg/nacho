use nacho_contracts::agent::TurnStop;
use nacho_contracts::llm::TokenUsage;
use serde_json::{Value, json};
use tokio::sync::mpsc;

pub type Events = mpsc::UnboundedSender<Value>;
pub type Outcome = Result<Reply, String>;

#[derive(Debug, Default)]
pub struct Reply {
    pub answer: String,
    pub stop: Option<TurnStop>,
}

impl Reply {
    pub fn success(answer: String) -> Self {
        Self { answer, stop: None }
    }

    pub fn stopped(answer: String, reason: &str, message: &str) -> Self {
        let message = if message.trim().is_empty() {
            description(reason)
        } else {
            message
        };
        Self {
            answer,
            stop: Some(TurnStop {
                reason: reason.to_owned(),
                message: message.to_owned(),
                retryable: false,
            }),
        }
    }

    pub fn with_retry(mut self, retryable: bool) -> Self {
        if let Some(stop) = &mut self.stop {
            stop.retryable = retryable;
        }
        self
    }

    pub fn interrupted(answer: String, message: &str) -> Self {
        Self {
            answer,
            stop: Some(TurnStop {
                reason: "interrupted".into(),
                message: message.into(),
                retryable: true,
            }),
        }
    }

    pub fn from_reason(answer: String, reason: &str) -> Self {
        match reason {
            "stop" | "end_turn" | "completed" | "stop_sequence" => Self::success(answer),
            "length" | "max_tokens" => Self::stopped(answer, "max_tokens", ""),
            "limit" | "max_turn_requests" => Self::stopped(answer, "max_turn_requests", ""),
            "cancelled" | "interrupted" => Self::stopped(answer, "cancelled", ""),
            "content_filter" | "refusal" => Self::stopped(answer, "refusal", ""),
            _ => Self::stopped(answer, "failed", &format!("Unexpected turn stop: {reason}")),
        }
    }

    pub fn frame(self) -> Value {
        match self.stop {
            None => json!({"type":"done","answer":self.answer,"stop_reason":"end_turn"}),
            Some(stop) => json!({
                "type":"error", "answer":self.answer, "message":stop.message,
                "stop_reason":stop.reason, "retryable":stop.retryable
            }),
        }
    }
}

fn description(reason: &str) -> &'static str {
    match reason {
        "max_tokens" => "Response truncated at the output token limit.",
        "max_turn_requests" => "The agent reached its turn limit.",
        "max_budget" => "The agent reached its budget limit.",
        "refusal" => "The agent declined to continue.",
        "cancelled" => "Turn cancelled.",
        _ => "The agent did not finish the turn.",
    }
}

pub fn activity(tx: &Events, kind: &str, data: &Value) {
    let _ = tx.send(json!({"type":"activity","kind":kind,"data":data}));
}

pub fn status(tx: &Events, detail: &str) {
    if !detail.trim().is_empty() {
        let _ = tx.send(json!({"type":"status","detail":detail}));
    }
}

pub fn notice(tx: &Events, severity: &str, message: &str) {
    if !message.trim().is_empty() {
        activity(
            tx,
            "notice",
            &json!({"severity":severity,"message":message}),
        );
    }
}

pub fn unknown(tx: &Events, name: &str) {
    if !name.is_empty() {
        activity(tx, "unhandled", &json!({"name":name}));
    }
}

pub fn usage(frames: &mut mpsc::UnboundedReceiver<Value>) -> Option<TokenUsage> {
    let mut usage = None;
    while let Ok(frame) = frames.try_recv() {
        if frame["type"] != "usage" {
            continue;
        }
        let read = |key: &str| u32::try_from(frame[key].as_u64().unwrap_or(0)).unwrap_or(u32::MAX);
        usage = Some(TokenUsage {
            prompt_tokens: read("input_tokens"),
            completion_tokens: read("output_tokens"),
            cache_read: read("cached_input_tokens"),
            cache_write: read("cache_write_tokens"),
        });
    }
    usage
}
