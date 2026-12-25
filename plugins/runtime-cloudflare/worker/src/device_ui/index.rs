use nacho_contracts::runtime::RuntimeDecisionActionReq;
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
    #[serde(default)]
    pub providers_changed: bool,
    pub threads: Option<Vec<Value>>,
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
    windows: BTreeMap<String, u64>,
    pub invalid_threads: usize,
    pub decisions_incomplete: bool,
    pub live_unavailable: Option<String>,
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

pub(crate) fn account_meta(id: &str, mut row: Value) -> Result<SessionMeta, KernelError> {
    if !valid_id(id)
        || row["session_id"] != id
        || row["runtime_id"] != "cloudflare"
        || row["deleted"] != false
    {
        return Err(invalid());
    }
    row["id"] = json!(id);
    let meta: SessionMeta = serde_json::from_value(row).map_err(|_| invalid())?;
    if meta.is_subagent() {
        return Err(invalid());
    }
    Ok(meta)
}

fn decode_thread(row: Value) -> Option<Thread> {
    row.get("kind")?;
    row.get("parent_session_id")?;
    row.get("forked_from_seq")?;
    let thread: Thread = serde_json::from_value(row).ok()?;
    valid_id(&thread.meta.id).then_some(thread)
}

impl Index {
    pub fn apply(&mut self, page: Page) -> bool {
        let mut changed = self.rev != Some(page.rev);
        self.rev = Some(page.rev);
        if let Some(threads) = page.threads {
            self.invalid_threads = 0;
            self.threads = threads
                .into_iter()
                .filter_map(|row| {
                    let thread = decode_thread(row);
                    self.invalid_threads += usize::from(thread.is_none());
                    thread
                })
                .filter(|row| !row.meta.is_subagent())
                .map(|row| (row.meta.id.clone(), row))
                .collect();
            self.windows.retain(|id, _| self.threads.contains_key(id));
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

    pub fn missing_decisions(&self) -> Vec<String> {
        self.pending
            .keys()
            .filter(|id| !self.decisions.contains_key(*id))
            .cloned()
            .collect()
    }

    pub fn finish_refresh(
        &mut self,
        selected: Option<&str>,
        live: Result<Value, KernelError>,
        changed: bool,
    ) -> Option<(&'static str, Value)> {
        let incomplete = self.decisions.len() != self.pending.len();
        let unavailable = selected.filter(|_| live.is_err()).map(str::to_owned);
        let notify = changed
            || self.decisions_incomplete != incomplete
            || self.live_unavailable != unavailable;
        self.decisions_incomplete = incomplete;
        self.live_unavailable = unavailable;
        let delta = self.replace_live(live.unwrap_or_default());
        if notify {
            Some((nacho_contracts::topics::UI_UPDATED, json!({"kind":"state"})))
        } else {
            delta
        }
    }

    pub fn require(&self, id: &str) -> Result<(), KernelError> {
        self.threads
            .contains_key(id)
            .then_some(())
            .ok_or_else(invalid)
    }

    pub fn matches_decision(&self, req: &RuntimeDecisionActionReq) -> bool {
        let id = req.decision_id.as_str();
        let submit_id = req.action_id.strip_prefix("submit_text:");
        let target = req
            .payload
            .get("request_id")
            .and_then(Value::as_str)
            .or(submit_id);
        if id.is_empty()
            || req.runtime_id != "cloudflare"
            || target != Some(id)
            || submit_id.is_some_and(|value| value != id)
            || req.payload.get("id").is_some_and(|value| value != id)
        {
            return false;
        }
        let mut records = self
            .decisions
            .values()
            .flatten()
            .filter(|entry| entry.value["decision"]["id"] == id);
        let Some(record) = records.next() else {
            return false;
        };
        records.next().is_none()
            && record.value["root_session_id"] == req.root_session_id
            && record.value["decision"]["request"]["session_id"].as_str()
                == req.session_id.as_deref()
    }

    pub fn sessions(&self) -> ListSessionsRes {
        ListSessionsRes {
            sessions: self.threads.values().map(|t| t.meta.clone()).collect(),
        }
    }

    pub fn set_window(&mut self, id: String, floor: Value) -> Result<Value, KernelError> {
        self.require(&id)?;
        let floor = floor.as_u64().filter(|seq| *seq > 0).ok_or_else(invalid)?;
        self.windows.insert(id, floor);
        Ok(json!({"ok":true}))
    }

    pub fn value(&self, namespace: &str, key: &str) -> Option<Value> {
        match namespace {
            super::WINDOW => self.windows.get(key).copied().map(Value::from),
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
            "thread_model" => self
                .threads
                .keys()
                .filter(|id| id.starts_with(prefix))
                .filter_map(|id| {
                    self.value(namespace, id).map(|value| KvEntry {
                        key: id.clone(),
                        value,
                    })
                })
                .collect(),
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
