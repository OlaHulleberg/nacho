use super::{FakeHost, run};

#[test]
fn turn_status_and_cancel_follow_the_thread_runtime() {
    let host = FakeHost::default();
    *host.remote_running.lock().unwrap() = Some(vec!["remote-1".to_owned()]);
    run(async {
        assert!(crate::runtime::is_session_running(&host, "remote-1").await);
        assert!(!crate::runtime::is_session_running(&host, "idle-1").await);
        crate::runtime::cancel_session_turn(&host, "remote-1").await;
    });
    assert_eq!(
        *host.remote_cancelled.lock().unwrap(),
        vec!["remote-1".to_owned()]
    );
}

#[test]
fn turn_status_falls_back_to_loop_without_runtimes() {
    let host = FakeHost::default();
    host.running_sessions
        .lock()
        .unwrap()
        .push("local-1".to_owned());
    run(async {
        assert!(crate::runtime::is_session_running(&host, "local-1").await);
    });
}
