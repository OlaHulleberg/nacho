#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;

use super::{FakeHost, block_on};

#[test]
fn turn_running_follows_the_thread_runtime() {
    let host = FakeHost::default();
    *host.remote_running.lock().unwrap() = BTreeSet::from(["remote-1".to_owned()]);
    assert!(block_on(crate::runtime::turn_running(&host, "remote-1")));
    assert!(!block_on(crate::runtime::turn_running(&host, "idle-1")));
}

#[test]
fn turn_running_falls_back_to_loop_without_runtimes() {
    let host = FakeHost::default();
    host.running.lock().unwrap().insert("local-1".to_owned());
    assert!(block_on(crate::runtime::turn_running(&host, "local-1")));
}
