use super::index::{Index, invalid};
use nacho_contracts::storage::{LogEntry, LogReadRes, LogTailQuery};
use nacho_kernel::KernelError;

pub(super) fn probe<'a>(
    index: &Index,
    caller: Option<&str>,
    query: &'a LogTailQuery,
) -> Result<&'a str, KernelError> {
    if caller != Some("nacho.ui.conversation")
        || !query.sequence_only
        || query.tail.limit != 1
        || query.before_seq.is_some()
    {
        return Err(invalid());
    }
    let id = query
        .tail
        .stream
        .strip_prefix("session:")
        .ok_or_else(invalid)?;
    index.require(id)?;
    Ok(id)
}

pub(super) fn sequence(seq: u64) -> LogReadRes {
    LogReadRes {
        entries: (seq > 0)
            .then_some(LogEntry {
                seq,
                data: serde_json::Value::Null,
            })
            .into_iter()
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn windows_are_local_to_a_warm_device_and_surviving_roots() {
        let mut index = Index::default();
        let window = crate::device_ui::WINDOW;
        let page = crate::device_ui::tests::page;
        index.apply(page());
        assert!(index.set_window("child".into(), json!(1)).is_err());
        assert!(index.set_window("a".into(), json!(0)).is_err());
        index.set_window("a".into(), json!(257)).unwrap();
        index.apply(page());
        assert_eq!(index.value(window, "a"), Some(json!(257)));
        assert_eq!(index.value(window, "b"), None);
        let mut other = Index::default();
        other.apply(page());
        assert_eq!(other.value(window, "a"), None);
        let mut removed = page();
        removed.threads = Some(vec![]);
        index.apply(removed);
        index.apply(page());
        assert_eq!(index.value(window, "a"), None);
    }

    #[test]
    fn only_conversation_can_probe_one_authorized_session_sequence() {
        let mut index = Index::default();
        let input = json!({"stream":"session:a","limit":1,"sequence_only":true});
        let conversation = Some("nacho.ui.conversation");
        let check = |index: &Index, caller, input| {
            probe(index, caller, &serde_json::from_value(input).unwrap()).is_ok()
        };
        assert!(!check(&index, conversation, input.clone()));
        index.apply(crate::device_ui::tests::page());
        assert!(check(&index, conversation, input.clone()));
        for caller in [None, Some("nacho.ui.sidebar"), Some(session_log::ID)] {
            assert!(!check(&index, caller, input.clone()));
        }
        for (key, value) in [
            ("limit", json!(2)),
            ("sequence_only", json!(false)),
            ("before_seq", json!(10)),
            ("stream", json!("session:child")),
            ("stream", json!("session:account-v1")),
            ("stream", json!("session:unknown")),
            ("stream", json!("other:a")),
        ] {
            let mut changed = input.clone();
            changed[key] = value;
            assert!(!check(&index, conversation, changed));
        }
        assert!(sequence(0).entries.is_empty());
        assert_eq!(
            json!(sequence(42)),
            json!({"entries":[{"seq":42,"data":null}]})
        );
    }
}
