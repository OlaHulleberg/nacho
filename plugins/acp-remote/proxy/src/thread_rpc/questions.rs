use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nacho_contracts::decision::{
    DecisionInput, DecisionOption, DecisionStep, ExternalQuestion, QuestionDelivery,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::codex_events::CodexEvents;

#[cfg(test)]
mod tests;

const MAX_WAIT_MS: u64 = 3_600_000;

struct Pending {
    rpc_id: Value,
    keys: Vec<String>,
    expires: Instant,
}

#[derive(Clone, Default)]
pub(crate) struct PendingQuestions(Arc<Mutex<BTreeMap<String, Pending>>>);

impl PendingQuestions {
    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Pending>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn accepts(&self, id: &str, answers: &BTreeMap<String, String>) -> bool {
        self.lock().get(id).is_some_and(|item| {
            item.expires > Instant::now()
                && (answers.is_empty()
                    || (item.keys.len() == answers.len()
                        && (0..item.keys.len()).all(|i| answers.contains_key(&format!("q{i}")))))
        })
    }
}

pub(super) struct Questions {
    turn: u64,
    pending: Option<PendingQuestions>,
    events: mpsc::UnboundedSender<Value>,
    followups: BTreeSet<String>,
    published_items: BTreeSet<String>,
    waiting: bool,
}

impl Questions {
    pub(super) fn new(
        turn: u64,
        pending: Option<PendingQuestions>,
        events: mpsc::UnboundedSender<Value>,
    ) -> Self {
        Self {
            turn,
            pending,
            events,
            followups: BTreeSet::new(),
            published_items: BTreeSet::new(),
            waiting: false,
        }
    }

    fn publish(&self, question: ExternalQuestion, waiting: bool) {
        let mut event = json!(question);
        event["type"] = json!("question");
        let _ = self.events.send(event);
        self.status(if waiting {
            "Waiting for your answer..."
        } else {
            "Question ready to answer"
        });
    }

    fn status(&self, detail: &str) {
        let _ = self.events.send(json!({"type":"status","detail":detail}));
    }

    pub(super) fn thread_status(&mut self, status: &Value, collector: &mut CodexEvents) {
        let waiting = status["activeFlags"]
            .as_array()
            .is_some_and(|flags| flags.iter().any(|flag| flag == "waitingOnUserInput"));
        if waiting == self.waiting {
            return;
        }
        self.waiting = waiting;
        if waiting {
            collector.flush_segment(&self.events);
            self.status("Waiting for your answer...");
        } else if self.next_timeout().is_none() {
            self.status("Thinking...");
        }
    }

    pub(super) fn enabled(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn request(&self, val: &Value, collector: &mut CodexEvents) -> Option<()> {
        let pending = self.pending.as_ref()?;
        let params = &val["params"];
        let questions = params["questions"].as_array()?;
        let keys: Vec<_> = questions
            .iter()
            .map(|q| nonempty(&q["id"]))
            .collect::<Option<_>>()?;
        if keys.iter().collect::<BTreeSet<_>>().len() != keys.len() {
            return None;
        }
        let ttl = params["autoResolutionMs"]
            .as_u64()
            .unwrap_or(MAX_WAIT_MS)
            .min(MAX_WAIT_MS);
        let question = build(questions, self.turn, QuestionDelivery::Blocking, Some(ttl))?;
        collector.flush_segment(&self.events);
        pending.lock().insert(
            question.id.clone(),
            Pending {
                rpc_id: val["id"].clone(),
                keys,
                expires: Instant::now() + Duration::from_millis(ttl),
            },
        );
        self.publish(question, params["isBlocking"] != false);
        Some(())
    }

    pub(super) fn message(&mut self, item: &Value) {
        if self.pending.is_some()
            && let Some(questions) = item["questions"].as_array()
            && let Some(question) = build(questions, self.turn, QuestionDelivery::FollowUp, None)
        {
            if let Some(id) = nonempty(&item["id"])
                && !self.published_items.insert(id)
            {
                return;
            }
            self.followups.insert(question.id.clone());
            self.publish(question, false);
        }
    }

    pub(super) fn answer(&self, id: &str, answers: BTreeMap<String, String>) -> Option<Value> {
        let pending = self.pending.as_ref()?.lock().remove(id)?;
        let mut result = serde_json::Map::new();
        for (i, key) in pending.keys.into_iter().enumerate() {
            if let Some(answer) = answers.get(&format!("q{i}")) {
                result.insert(key, json!({"answers":[answer]}));
            }
        }
        self.close(id);
        Some(json!({"jsonrpc":"2.0","id":pending.rpc_id,"result":{"answers":result}}))
    }

    pub(super) fn resolved(&self, rpc_id: &Value) {
        if let Some(pending) = &self.pending {
            let mut map = pending.lock();
            if let Some(id) = map
                .iter()
                .find(|(_, p)| p.rpc_id == *rpc_id)
                .map(|(k, _)| k.clone())
            {
                map.remove(&id);
                drop(map);
                self.close(&id);
            }
        }
    }

    pub(super) fn next_timeout(&self) -> Option<(String, Instant)> {
        self.pending
            .as_ref()?
            .lock()
            .iter()
            .min_by_key(|(_, p)| p.expires)
            .map(|(id, p)| (id.clone(), p.expires))
    }

    pub(super) fn received(&mut self, id: &str) {
        if self.followups.remove(id) {
            self.close(id);
        } else if !id.starts_with("question-")
            && self.followups.len() == 1
            && let Some(key) = self.followups.pop_first()
        {
            self.close(&key);
        }
    }

    fn close(&self, id: &str) {
        let _ = self
            .events
            .send(json!({"type":"question_closed","turn_id":self.turn,"id":id}));
        if self.next_timeout().is_none() && self.followups.is_empty() {
            self.status("Thinking...");
        }
    }
}

impl Drop for Questions {
    fn drop(&mut self) {
        if let Some(pending) = &self.pending {
            let items = std::mem::take(&mut *pending.lock());
            for id in items.keys() {
                self.close(id);
            }
        }
    }
}

pub(super) async fn expired(timeout: Option<(String, Instant)>) -> String {
    let Some((id, deadline)) = timeout else {
        return std::future::pending().await;
    };
    tokio::time::sleep_until(deadline).await;
    id
}

fn nonempty(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}

fn build(
    questions: &[Value],
    turn_id: u64,
    delivery: QuestionDelivery,
    ttl_ms: Option<u64>,
) -> Option<ExternalQuestion> {
    if questions.is_empty() {
        return None;
    }
    let steps = questions
        .iter()
        .enumerate()
        .map(|(i, q)| step(i, q, delivery))
        .collect::<Option<_>>()?;
    Some(ExternalQuestion {
        id: format!("question-{}", crate::steering::uuid().ok()?),
        turn_id,
        delivery,
        steps,
        ttl_ms,
    })
}

fn step(index: usize, q: &Value, delivery: QuestionDelivery) -> Option<DecisionStep> {
    if q["isSecret"] == true {
        return None;
    }
    let title = nonempty(&q["question"]).or_else(|| nonempty(&q["title"]))?;
    let options = q["options"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(i, opt)| {
            Some(DecisionOption {
                id: format!("o{i}"),
                label: nonempty(opt).or_else(|| nonempty(&opt["label"]))?,
                description: opt["description"].as_str().unwrap_or_default().to_owned(),
                icon: None,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let input = if options.is_empty() {
        DecisionInput::Text {
            placeholder: None,
            default_value: None,
            multiline: false,
            required: true,
            max_length: None,
        }
    } else {
        DecisionInput::SingleChoice {
            options,
            allow_text: delivery == QuestionDelivery::FollowUp || q["isOther"] == true,
        }
    };
    Some(DecisionStep {
        id: format!("q{index}"),
        title,
        description: q["header"].as_str().unwrap_or_default().to_owned(),
        input,
    })
}
