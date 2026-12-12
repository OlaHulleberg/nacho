use super::{invalid, store};
use crate::{
    Connection,
    host::{Host, HostError},
    ownership::{Scope, digest},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Proof {
    pub session: String,
    pub vm: String,
    pub revision: u64,
    pub holders: u64,
    pub state: State,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(super) enum State {
    InUse,
    Dirty,
    Clean,
    Releasing,
    Released(String),
    Deleting,
}

pub struct Operation {
    key: String,
    revision: u64,
}

pub enum Outcome {
    Dirty,
    Clean,
    Released(String),
}

pub(super) fn key(cfg: &Connection, claim: &str) -> String {
    format!(
        "workspace:{}:{claim}",
        digest(cfg.api_base.trim_end_matches('/'))
    )
}

impl Operation {
    pub async fn start<H: Host>(
        host: &H,
        cfg: &Connection,
        session: &str,
        exclusive: bool,
    ) -> Result<Self, HostError> {
        let scope = Scope::new(host, cfg, Some(session)).await?;
        let key = key(
            cfg,
            scope.labels()["nacho_claim"].as_str().ok_or_else(invalid)?,
        );
        loop {
            let old: Option<Proof> = store::read(host, &key).await?;
            let mut next = old.clone().unwrap_or_else(|| Proof {
                session: session.into(),
                vm: String::new(),
                revision: 0,
                holders: 0,
                state: State::InUse,
            });
            if next.session != session
                || matches!(next.state, State::Deleting | State::Releasing)
                || (exclusive && next.holders != 0)
            {
                return Err(HostError::new("boat_busy", "Workspace in use or retired"));
            }
            next.holders = next.holders.checked_add(1).ok_or_else(invalid)?;
            next.revision = next.revision.checked_add(1).ok_or_else(invalid)?;
            next.state = if exclusive {
                State::Releasing
            } else if next.holders == 1 {
                State::InUse
            } else {
                next.state
            };
            if store::swap(host, &key, old.as_ref(), &next).await? {
                return Ok(Self {
                    key,
                    revision: next.revision,
                });
            }
        }
    }

    pub async fn finish<H: Host>(
        self,
        host: &H,
        vm: &str,
        outcome: Outcome,
    ) -> Result<(), HostError> {
        loop {
            let old: Proof = store::read(host, &self.key).await?.ok_or_else(invalid)?;
            let mut next = old.clone();
            if !vm.is_empty() {
                if !old.vm.is_empty() && old.vm != vm {
                    return Err(invalid());
                }
                next.vm = vm.into();
            }
            next.holders = old.holders.checked_sub(1).ok_or_else(invalid)?;
            next.revision = old.revision.checked_add(1).ok_or_else(invalid)?;
            next.state = match &outcome {
                Outcome::Released(stamp) if old.state == State::Releasing && next.holders == 0 => {
                    State::Released(stamp.clone())
                }
                Outcome::Clean
                    if old.state == State::InUse
                        && next.holders == 0
                        && old.revision == self.revision =>
                {
                    State::Clean
                }
                _ => State::Dirty,
            };
            if store::swap(host, &self.key, Some(&old), &next).await? {
                return Ok(());
            }
        }
    }
}

pub fn clean(changes: &Value) -> bool {
    ["files", "diffs", "bases"]
        .iter()
        .all(|k| changes[k].as_object().is_some_and(|m| m.is_empty()))
        && changes["deleted_files"]
            .as_array()
            .is_some_and(Vec::is_empty)
        && changes["status"]["files"]
            .as_array()
            .is_some_and(Vec::is_empty)
        && changes["status"]["total_additions"] == 0
        && changes["status"]["total_deletions"] == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{HostFuture, block_on};
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct KvHost(Mutex<BTreeMap<(String, String), Value>>);

    impl Host for KvHost {
        fn call<'a>(
            &'a self,
            service: &'a str,
            method: &'a str,
            input: Value,
        ) -> HostFuture<'a, Result<Value, HostError>> {
            Box::pin(async move {
                assert_eq!(service, nacho_contracts::services::STORAGE);
                let mut kv = self.0.lock().unwrap();
                let key = (
                    input["namespace"].as_str().unwrap().to_owned(),
                    input["key"].as_str().unwrap().to_owned(),
                );
                match method {
                    "kv_get" => Ok(json!({ "value": kv.get(&key).cloned() })),
                    "kv_compare_put" => {
                        let expected = input
                            .get("expected")
                            .filter(|v| !v.is_null())
                            .cloned();
                        if kv.get(&key).cloned() != expected {
                            return Ok(json!(false));
                        }
                        kv.insert(key, input["value"].clone());
                        Ok(json!(true))
                    }
                    other => Err(HostError::new("unexpected", other)),
                }
            })
        }

        fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
            Box::pin(async { Ok(()) })
        }
    }

    fn cfg() -> Connection {
        Connection {
            api_key: "fixture".into(),
            org: Some("alpha".into()),
            deployment_id: Some("dep".into()),
            ..Default::default()
        }
    }

    fn proof(host: &KvHost, key: &str) -> Proof {
        block_on(store::read(host, key)).unwrap().unwrap()
    }

    #[test]
    fn overlapping_exec_and_changes_preserves_dirty_state() -> Result<(), HostError> {
        let host = KvHost::default();
        let cfg = cfg();

        let exec_op = block_on(Operation::start(&host, &cfg, "sess-1", false))?;
        let key = exec_op.key.clone();
        let changes_op = block_on(Operation::start(&host, &cfg, "sess-1", false))?;
        block_on(exec_op.finish(&host, "vm-1", Outcome::Dirty))?;
        assert_eq!(proof(&host, &key).state, State::Dirty);
        block_on(changes_op.finish(&host, "vm-1", Outcome::Clean))?;
        let after = proof(&host, &key);
        assert_eq!(after.holders, 0);
        assert_eq!(after.state, State::Dirty);

        let changes_first = block_on(Operation::start(&host, &cfg, "sess-1", false))?;
        let exec_second = block_on(Operation::start(&host, &cfg, "sess-1", false))?;
        block_on(exec_second.finish(&host, "vm-1", Outcome::Dirty))?;
        block_on(changes_first.finish(&host, "vm-1", Outcome::Clean))?;
        assert_eq!(proof(&host, &key).state, State::Dirty);

        let exec_overlap = block_on(Operation::start(&host, &cfg, "sess-1", false))?;
        let changes_early = block_on(Operation::start(&host, &cfg, "sess-1", false))?;
        block_on(changes_early.finish(&host, "vm-1", Outcome::Clean))?;
        block_on(exec_overlap.finish(&host, "vm-1", Outcome::Dirty))?;
        assert_eq!(proof(&host, &key).state, State::Dirty);

        let solo_changes = block_on(Operation::start(&host, &cfg, "sess-1", false))?;
        block_on(solo_changes.finish(&host, "vm-1", Outcome::Clean))?;
        let clean_proof = proof(&host, &key);
        assert_eq!(clean_proof.holders, 0);
        assert_eq!(clean_proof.state, State::Clean);
        Ok(())
    }
}
