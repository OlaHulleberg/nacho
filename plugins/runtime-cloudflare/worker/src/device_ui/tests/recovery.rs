use super::*;
use crate::device_ui::index::{Pending, invalid};
use nacho_contracts::storage::KvEntry;

fn pending(rev: u64) -> Page {
    let mut state = page();
    state.threads.as_mut().unwrap().truncate(2);
    state.pending = [("a", rev), ("b", 1)]
        .map(|(id, revision)| Pending {
            root_session_id: id.into(),
            revision,
        })
        .into();
    state
}

fn entry(id: &str) -> KvEntry {
    KvEntry {
        key: format!("{id}/{id}-ask"),
        value: json!({"root_session_id":id, "decision":{"id":format!("{id}-ask"),"request":{"session_id":id}}}),
    }
}

fn can_resolve(index: &Index, id: &str) -> bool {
    let target = format!("{id}-ask");
    let request = json!({
        "decision_id":target, "root_session_id":id, "session_id":id, "runtime_id":"cloudflare",
        "action_id":"resolve", "payload":{"request_id":target, "action_id":"accept"}
    });
    index.matches_decision(&serde_json::from_value(request).unwrap())
}

#[test]
fn failed_decision_read_evicts_stale_approval_without_poisoning_successful_peer() {
    let mut index = Index::default();
    index.apply(pending(1));
    for id in ["a", "b"] {
        index.decisions.insert(id.into(), vec![entry(id)]);
        assert!(can_resolve(&index, id));
    }
    assert!(index.apply(pending(2)));
    assert_eq!(index.missing_decisions(), ["a"]);
    let event = index.finish_refresh(None, Ok(Value::Null), true).unwrap();
    assert_eq!(event.0, topics::UI_UPDATED);
    assert!(!can_resolve(&index, "a"));
    assert!(can_resolve(&index, "b"));
    assert!(index.status().is_some());
    assert!(!index.apply(pending(2)));
    assert!(index.finish_refresh(None, Ok(Value::Null), false).is_none());
    assert_eq!(index.missing_decisions(), ["a"]);
    index.decisions.insert("a".into(), vec![entry("a")]);
    let event = index.finish_refresh(None, Ok(Value::Null), false).unwrap();
    assert_eq!(event.0, topics::UI_UPDATED);
    assert!(index.status().is_none());
    assert!(can_resolve(&index, "a"));
}

#[test]
fn live_failure_removes_stale_draft_and_invalidates_on_recovery_without_new_revision() {
    let mut index = Index::default();
    let mut state = pending(1);
    state.pending.clear();
    index.apply(state);
    let live = json!({"session_id":"a","seq":5,"loop_stream":"draft"});
    index.finish_refresh(Some("a"), Ok(live), true);
    assert!(index.status().is_none());
    let fail = |index: &mut Index| index.finish_refresh(Some("a"), Err(invalid()), false);
    assert_eq!(fail(&mut index).unwrap().0, topics::UI_UPDATED);
    assert!(index.value("loop_stream", "a").is_none());
    assert!(index.running.contains("a"));
    assert_eq!(index.live_unavailable.as_deref(), Some("a"));
    assert!(index.status().is_some());
    assert!(fail(&mut index).is_none());
    let event = index.finish_refresh(None, Ok(Value::Null), false).unwrap();
    assert_eq!(event.0, topics::UI_UPDATED);
    assert!(index.status().is_none());
}

#[test]
fn malformed_rows_are_not_promoted_or_available_for_actions_and_other_roots_survive() {
    for (key, value) in [
        ("kind", json!("legacy")),
        ("title_source", json!("invalid")),
        ("parent_session_id", json!(true)),
        ("forked_from_seq", json!(-1)),
        ("created_at_ms", json!(-1)),
    ] {
        let mut index = Index::default();
        index.apply(pending(1));
        index.decisions.insert("a".into(), vec![entry("a")]);
        let mut bad = pending(1);
        bad.rev += 1;
        bad.threads.as_mut().unwrap()[0][key] = value;
        assert!(index.apply(bad));
        assert_eq!(index.invalid_threads, 1);
        assert!(index.require("a").is_err());
        assert!(!can_resolve(&index, "a"));
        assert!(!index.running.contains("a"));
        assert_eq!(index.missing_decisions(), ["b"]);
        assert!(index.require("b").is_ok());
        let mut unchanged = pending(1);
        unchanged.rev += 1;
        unchanged.threads = None;
        assert!(!index.apply(unchanged));
        assert!(index.status().is_some());
        let mut restored = pending(1);
        restored.rev += 2;
        assert!(index.apply(restored));
        assert!(index.require("a").is_ok());
        assert_eq!(index.invalid_threads, 0);
        assert!(!can_resolve(&index, "a"));
    }
}
