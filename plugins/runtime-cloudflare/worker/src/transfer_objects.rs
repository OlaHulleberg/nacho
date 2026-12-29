use nacho_contracts::file_store::{MAX_OUTPUT_FILE_BYTES, OutputObject};
use nacho_contracts::session::SessionMeta;
use nacho_orchestration::{Direction, TransferSource};
use serde_json::Value;

pub(crate) fn local_endpoints<'a>(
    direction: Direction,
    source: TransferSource,
    (caller_logical, caller_workspace): (&'a str, &'a str),
    child: &'a str,
) -> (&'a str, &'a str) {
    match (direction, source) {
        (Direction::Push, TransferSource::Output) => (caller_logical, child),
        (Direction::Push, _) => (caller_workspace, child),
        (Direction::Pull, _) => (child, caller_workspace),
    }
}

pub(crate) fn isolated_child(
    target: &SessionMeta,
    caller: &str,
    peer: &str,
    workspace: &str,
) -> bool {
    target.id == peer
        && target.is_subagent()
        && !target.archived
        && target.parent_session_id.as_deref() == Some(caller)
        && workspace == peer
}

pub(crate) fn belongs_to(object: &OutputObject, owner: &str) -> bool {
    let prefix = format!("nacho/outputs/v1/{owner}/");
    object.size_bytes <= MAX_OUTPUT_FILE_BYTES
        && !object.etag.is_empty()
        && object
            .key
            .strip_prefix(&prefix)
            .is_some_and(|key| key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(crate) fn published(mut meta: Value, id: &str, now: u64) -> Option<OutputObject> {
    let object: OutputObject = serde_json::from_value(meta["object"].take()).ok()?;
    (meta["id"] == id
        && meta["deleting"] != true
        && meta["size_bytes"] == object.size_bytes
        && meta["expires_at_ms"].as_u64()? > now)
        .then_some(object)
}

