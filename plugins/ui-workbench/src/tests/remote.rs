#![allow(clippy::unwrap_used)]

use super::{FakeHost, block_on};

#[test]
fn turn_running_follows_the_thread_runtime() {
    let host = FakeHost::default();
    *host.remote_running.lock().unwrap() = vec!["remote-1".to_owned()];
    assert!(block_on(crate::lineage::turn_running(&host, "remote-1")));
    assert!(!block_on(crate::lineage::turn_running(&host, "sess-2")));
}

#[test]
fn turn_running_falls_back_to_loop_without_runtimes() {
    let host = FakeHost::default();
    assert!(block_on(crate::lineage::turn_running(&host, "sess-2")));
}
