use crate::host::{Host, HostError, call_json, decode, encode};
use nacho_contracts::{
    services,
    storage::{LogAppendReq, LogAppendRes, LogReadReq, LogReadRes},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Default, Serialize, Deserialize)]
pub enum State {
    #[default]
    Vacant,
    Creating {
        deadline_ms: u64,
        idempotency_key: String,
    },
    Uncertain,
    Bound(String),
}

#[derive(Serialize, Deserialize)]
struct Transition {
    expected_epoch: u64,
    next: State,
}

#[derive(Default)]
pub struct Journal {
    pub epoch: u64,
    pub state: State,
    cursor: u64,
}

async fn append<H: Host>(host: &H, stream: &str, data: Value) -> Result<u64, HostError> {
    let res: LogAppendRes = call_json(
        host,
        services::STORAGE,
        "log_append",
        &LogAppendReq {
            stream: stream.into(),
            data,
        },
    )
    .await?;
    Ok(res.seq)
}

async fn read<H: Host>(
    host: &H,
    stream: &str,
    after_seq: u64,
    limit: usize,
) -> Result<LogReadRes, HostError> {
    call_json(
        host,
        services::STORAGE,
        "log_read",
        &LogReadReq {
            stream: stream.into(),
            after_seq,
            limit: Some(limit),
        },
    )
    .await
}

pub async fn local_deployment<H: Host>(host: &H) -> Result<String, HostError> {
    let stream = "boat:deployment";
    if let Some(entry) = read(host, stream, 0, 1).await?.entries.into_iter().next() {
        return decode(entry.data);
    }
    let bytes = crate::random_bytes_32()
        .ok_or_else(|| HostError::new("boat_rng", "Cannot allocate local deployment"))?;
    let id = crate::ownership::digest(bytes);
    if append(host, stream, Value::String(id.clone())).await? == 1 {
        return Ok(id);
    }
    let entry = read(host, stream, 0, 1)
        .await?
        .entries
        .into_iter()
        .next()
        .ok_or_else(stale)?;
    decode(entry.data)
}

fn stale() -> HostError {
    HostError::new("boat_claim", "Incomplete Boat claim history")
}

impl Journal {
    fn apply(&mut self, seq: u64, transition: Transition) -> Result<(), HostError> {
        if seq != self.cursor + 1 {
            return Err(stale());
        }
        self.cursor = seq;
        if self.epoch == transition.expected_epoch {
            self.epoch = seq;
            self.state = transition.next;
        }
        Ok(())
    }

    pub async fn refresh<H: Host>(&mut self, host: &H, stream: &str) -> Result<(), HostError> {
        loop {
            let page = read(host, stream, self.cursor, 64).await?;
            let count = page.entries.len();
            for entry in page.entries {
                self.apply(entry.seq, decode(entry.data)?)?;
            }
            if count < 64 {
                return Ok(());
            }
        }
    }

    pub async fn compare_exchange<H: Host>(
        &mut self,
        host: &H,
        stream: &str,
        next: State,
    ) -> Result<bool, HostError> {
        let transition = Transition {
            expected_epoch: self.epoch,
            next,
        };
        let seq = append(host, stream, encode(&transition)?).await?;
        self.refresh(host, stream).await?;
        if self.cursor < seq {
            return Err(stale());
        }
        Ok(self.epoch == seq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn creating() -> State {
        State::Creating {
            deadline_ms: 1000,
            idempotency_key: "operation".into(),
        }
    }

    #[test]
    fn only_first_append_at_an_epoch_can_own_create() -> Result<(), HostError> {
        let mut journal = Journal::default();
        journal.apply(
            1,
            Transition {
                expected_epoch: 0,
                next: creating(),
            },
        )?;
        journal.apply(
            2,
            Transition {
                expected_epoch: 0,
                next: creating(),
            },
        )?;
        assert_eq!(journal.epoch, 1);
        journal.apply(
            3,
            Transition {
                expected_epoch: 1,
                next: State::Bound("owned".into()),
            },
        )?;
        journal.apply(
            4,
            Transition {
                expected_epoch: 1,
                next: State::Vacant,
            },
        )?;
        assert!(matches!(journal.state,State::Bound(id) if id=="owned"));
        assert_eq!(journal.epoch, 3);
        Ok(())
    }

    #[test]
    fn missing_epoch_fails_closed() {
        let mut journal = Journal::default();
        assert!(
            journal
                .apply(
                    2,
                    Transition {
                        expected_epoch: 0,
                        next: creating()
                    }
                )
                .is_err()
        );
        assert_eq!(journal.epoch, 0);
    }
}
