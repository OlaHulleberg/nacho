use nacho_contracts::agent::CompactReq;
use super::*;

pub(super) fn queue_completions(host: &FakeHost, contents: &[&str]) {
    let mut queue = host
        .completions
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for content in contents {
        queue.push_back(response(content, Vec::new()));
    }
}

#[allow(clippy::unwrap_used)]
pub(super) fn stored_checkpoint(host: &FakeHost) -> LoopCheckpoint {
    host.checkpoint
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
        .unwrap()
}

pub(super) fn compact_request() -> CompactReq {
    CompactReq {
        session_id: "session".to_owned(),
    }
}
