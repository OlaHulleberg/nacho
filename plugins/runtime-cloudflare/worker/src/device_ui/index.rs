use nacho_contracts::session::{ListSessionsRes, SessionMeta};
use nacho_contracts::storage::{KvEntry, KvListRes};
use nacho_kernel::KernelError;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
pub(super) struct Thread {
    #[serde(flatten)]
    pub meta: SessionMeta,
    pub model_json: Option<String>,
    pub project_id: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Pending {
    pub root_session_id: String,
    pub revision: u64,
}

#[derive(Deserialize)]
pub(super) struct Page {
    pub rev: u64,
    pub threads: Option<Vec<Thread>>,
    pub running: BTreeSet<String>,
    pub pending: Vec<Pending>,
}

#[derive(Default)]
pub(super) struct Index {
    pub rev: Option<u64>,
    pub threads: BTreeMap<String, Thread>,
    pub running: BTreeSet<String>,
    pub pending: BTreeMap<String, u64>,
    pub decisions: BTreeMap<String, Vec<KvEntry>>,
    pub live: Value,
}

pub(super) fn invalid() -> KernelError {
    KernelError::plugin("runtime_unavailable", "Thread unavailable in this account.")
}

pub(super) fn valid_id(id: &str) -> bool {
    (1..=256).contains(&id.len())
        && !matches!(id, "." | ".." | "account-v1" | "ui" | "sandbox-pool")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

impl Index {
    pub fn apply(&mut self, page: Page) -> bool {
        let mut changed = self.rev != Some(page.rev);
        self.rev = Some(page.rev);
        if let Some(threads) = page.threads {
            self.threads = threads
                .into_iter()
                .filter(|row| valid_id(&row.meta.id) && !row.meta.is_subagent())
                .map(|row| (row.meta.id.clone(), row))
                .collect();
        }
        let running = page
            .running
            .into_iter()
            .filter(|id| self.threads.contains_key(id))
            .collect();
        let pending = page
            .pending
            .into_iter()
            .filter(|row| self.threads.contains_key(&row.root_session_id))
            .map(|row| (row.root_session_id, row.revision))
            .collect();
        changed |= self.running != running || self.pending != pending;
        self.decisions
            .retain(|id, _| self.pending.get(id) == pending.get(id) && pending.contains_key(id));
        self.running = running;
        self.pending = pending;
        changed
    }

    pub fn require(&self, id: &str) -> Result<(), KernelError> {
        self.threads
            .contains_key(id)
            .then_some(())
            .ok_or_else(invalid)
    }

    pub fn sessions(&self) -> ListSessionsRes {
        ListSessionsRes {
            sessions: self.threads.values().map(|t| t.meta.clone()).collect(),
        }
    }

    pub fn value(&self, namespace: &str, key: &str) -> Option<Value> {
        match namespace {
            "thread_model" => {
                serde_json::from_str(self.threads.get(key)?.model_json.as_ref()?).ok()
            }
            "project_sessions" => self.threads.get(key)?.project_id.clone().map(Value::String),
            "loop_stream" | "exec_stream" if self.live["session_id"] == key => {
                self.live.get(namespace).filter(|v| !v.is_null()).cloned()
            }
            _ => None,
        }
    }

    pub fn list(&self, namespace: &str, prefix: &str) -> Option<KvListRes> {
        let entries = match namespace {
            "loop_status" => self
                .running
                .iter()
                .filter(|id| id.starts_with(prefix))
                .map(|id| KvEntry {
                    key: id.clone(),
                    value: json!({"session_id":id,"running":true}),
                })
                .collect(),
            "decision_projections" => self
                .decisions
                .values()
                .flatten()
                .filter(|item| item.key.starts_with(prefix))
                .cloned()
                .collect(),
            _ => return None,
        };
        Some(KvListRes { entries })
    }

    pub fn replace_live(&mut self, live: Value) -> Option<(&'static str, Value)> {
        if live == self.live {
            return None;
        }
        let prev = std::mem::replace(&mut self.live, live);
        let current = &self.live;
        let id = &current["session_id"];
        if let Some(text) = current["loop_stream"].as_str()
            && !text.is_empty()
            && ["session_id", "seq", "status", "exec_stream"]
                .iter()
                .all(|key| current[key] == prev[key])
        {
            return Some((
                nacho_contracts::topics::AGENT_DELTA,
                json!({"session_id":id,"text":text}),
            ));
        }
        Some((
            nacho_contracts::topics::UI_UPDATED,
            json!({"kind":"state","session_id":id}),
        ))
    }
}
