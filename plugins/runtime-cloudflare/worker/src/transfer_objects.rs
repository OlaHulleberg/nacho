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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_direct_live_children_with_their_own_workspace_can_transfer() -> serde_json::Result<()> {
        let mut child: SessionMeta = serde_json::from_value(json!({
            "id":"child", "title":"Worker", "kind":"subagent", "parent_session_id":"parent"
        }))?;
        assert!(isolated_child(&child, "parent", "child", "child"));
        assert!(!isolated_child(&child, "parent", "child", "parent"));
        assert!(!isolated_child(&child, "other", "child", "child"));
        assert!(!isolated_child(&child, "parent", "other", "other"));
        child.archived = true;
        assert!(!isolated_child(&child, "parent", "child", "child"));
        Ok(())
    }

    #[test]
    fn shared_parent_pushing_output_uses_logical_session_and_container_uses_workspace() {
        assert_eq!(
            local_endpoints(
                Direction::Push,
                TransferSource::Output,
                ("sub-shared", "root"),
                "sub-sandbox",
            ),
            ("sub-shared", "sub-sandbox")
        );
        assert_eq!(
            local_endpoints(
                Direction::Push,
                TransferSource::Container,
                ("sub-shared", "root"),
                "sub-sandbox",
            ),
            ("root", "sub-sandbox")
        );
        assert_eq!(
            local_endpoints(
                Direction::Pull,
                TransferSource::Output,
                ("sub-shared", "root"),
                "sub-sandbox",
            ),
            ("sub-sandbox", "root")
        );
    }

    #[test]
    fn reject_cross_owner_oversize_or_malformed_snapshots() {
        let mut object = OutputObject {
            key: format!("nacho/outputs/v1/owner/{}", "1".repeat(64)),
            etag: "a".into(),
            size_bytes: MAX_OUTPUT_FILE_BYTES,
        };
        assert!(belongs_to(&object, "owner"));
        assert!(!belongs_to(&object, "other"));
        object.size_bytes += 1;
        assert!(!belongs_to(&object, "owner"));
        object.size_bytes = 0;
        object.key.push_str("/../other");
        assert!(!belongs_to(&object, "owner"));
    }

    #[test]
    fn only_live_matching_output_metadata_can_be_imported() {
        let mut row = json!({"id":"artifact","size_bytes":2,"expires_at_ms":12,
            "object":{"size_bytes":2,"key":"key","etag":"tag"}});
        assert!(published(row.clone(), "artifact", 11).is_some());
        assert!(published(row.clone(), "other", 11).is_none());
        assert!(published(row.clone(), "artifact", 12).is_none());
        row["deleting"] = json!(true);
        assert!(published(row.clone(), "artifact", 11).is_none());
        row["deleting"] = json!(false);
        row["size_bytes"] = json!(1);
        assert!(published(row, "artifact", 11).is_none());
    }
}
