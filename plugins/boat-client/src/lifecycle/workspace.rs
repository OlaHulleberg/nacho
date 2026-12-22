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
