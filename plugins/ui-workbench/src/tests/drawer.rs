use serde_json::{Value, json};

use super::{action, block_on, host, render};
use crate::state;

#[test]
fn stale_actions_cannot_reopen_the_drawer_or_cross_threads() {
    let host = host();
    host.seed_studio(json!({"drawer":"files","selected_session_id":"sess-1"}));
    let stale = block_on(state::load(&host)).expect("studio");
    let closed = json!({"drawer":"closed","selected_session_id":"sess-1"});
    host.seed_studio(closed.clone());
    assert!(
        !block_on(state::save(
            &host,
            stale,
            json!({"selected_file":"notes.md"})
        ))
        .expect("compare")
    );
    let payload = json!({"drawer":"agents","session_id":"sess-1"});
    assert!(!action(&host, "set_drawer", payload.clone()).ok);
    assert!(!render(&host).contains("workbench-frame"));
    assert_eq!(host.studio(), closed);
    for session in [Value::Null, json!("sess-2")] {
        host.seed_studio(json!({"drawer":"changes","selected_session_id":session}));
        assert!(!action(&host, "set_drawer", payload.clone()).ok);
        assert_eq!(host.studio()["drawer"], "changes");
    }
}
