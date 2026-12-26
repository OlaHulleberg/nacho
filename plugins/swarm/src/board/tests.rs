#![allow(clippy::unwrap_used)]

use std::sync::Mutex;
use std::task::{Context, Waker};

use serde_json::Value;

use super::*;
use crate::host::HostFuture;

struct TestHost {
    board: Mutex<Value>,
}

impl Host for TestHost {
    fn call<'a>(
        &'a self,
        _: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async move {
            match method {
                "kv_get" if input["namespace"] == "swarm_session_board" => {
                    Ok(json!({"value":"board"}))
                }
                "kv_get" => Ok(json!({"value": *self.board.lock().unwrap()})),
                "kv_compare_put" | "kv_put" => {
                    tokio::task::yield_now().await;
                    let mut board = self.board.lock().unwrap();
                    if method == "kv_compare_put" && input["expected"] != *board {
                        return Ok(json!(false));
                    }
                    *board = input["value"].clone();
                    Ok(json!(true))
                }
                "cancel_turn" => Ok(Value::Null),
                "log_append" => Ok(json!({"seq":4})),
                "log_read" => Ok(json!({"entries":[]})),
                _ => Err(HostError::new("unexpected_method", method)),
            }
        })
    }

    fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

fn worker(name: &str) -> Value {
    json!({
        "name":name, "session_id":name, "is_coordinator":false,
        "added_by":"coordinator", "state":"working", "brief":"test", "last_read_seq":0
    })
}

fn check_completion(name: &str, overlap: bool) {
    let host = TestHost {
        board: Mutex::new(json!({
            "board_id":"board", "title":"test", "coordinator_session_id":"owner",
            "members":[worker("worker-1"),worker("worker-2")], "next_seq":4
        })),
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut completion = std::pin::pin!(finalize_member_wake(&host, "board", name, 3, 0));
        if overlap {
            let mut cx = Context::from_waker(Waker::noop());
            assert!(completion.as_mut().poll(&mut cx).is_pending());
        }
        let kill = SwarmKillReq {
            session_id: "owner".into(),
            name: "worker-2".into(),
        };
        assert!(kill_member(&host, kill).await.unwrap().killed);
        let acknowledged = store::load_board(&host, "board").await.unwrap().unwrap();
        assert_eq!(acknowledged.members[1].state, SwarmMemberState::Killed);
        assert_eq!(acknowledged.next_seq, 5);

        completion.await.unwrap();
        let board = store::load_board(&host, "board").await.unwrap().unwrap();
        assert_eq!(board.members[1].state, SwarmMemberState::Killed);
        assert_eq!(board.next_seq, 5);
        if name == "worker-1" {
            assert_eq!(board.members[0].state, SwarmMemberState::Waiting);
            assert_eq!(board.members[0].last_read_seq, 3);
        }
    });
}

#[test]
fn killed_worker_completion_overlaps_kill() {
    check_completion("worker-2", true);
}

#[test]
fn sibling_completion_overlaps_kill() {
    check_completion("worker-1", true);
}

#[test]
fn completions_after_kill() {
    check_completion("worker-2", false);
    check_completion("worker-1", false);
}
