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
                "log_read" => {
                    let entries = self.board.lock().unwrap()["entries"].clone();
                    let after = input["after_seq"].as_u64().unwrap_or_default();
                    let limit = input["limit"].as_u64().unwrap_or(1000);
                    let rows: Vec<_> = entries
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|row| row["seq"].as_u64().unwrap() > after)
                        .take(limit as usize)
                        .collect();
                    Ok(json!({"entries":rows}))
                }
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

fn history_host(size: usize, body: &str) -> TestHost {
    let entries: Vec<_> = (1..=size)
        .map(|seq| json!({"seq":seq,"data":{"body":body}}))
        .collect();
    let mut member = worker("reader");
    member["brief"] = json!("b".repeat(301));
    TestHost {
        board: Mutex::new(json!({
            "board_id":"board", "title":"test", "coordinator_session_id":"owner",
            "members":[member], "next_seq":size+1, "entries":entries
        })),
    }
}

#[test]
fn swarm_pages_bound_counts_and_preserve_full_storage() {
    let host = history_host(501, &"a".repeat(2100));
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(async {
            let mut req = SwarmReadReq {
                session_id: Some("reader".into()),
                ..Default::default()
            };
            let first = read_board(&host, req.clone()).await.unwrap();
            assert_eq!(first.page.returned, 20);
            assert!(first.page.has_more);
            assert_eq!(first.page.next_after_seq, Some(20));
            assert_eq!(first.page.truncated_strings, 21);
            assert!(first.messages[0].body.contains("truncated 100"));
            assert!(
                first.board.unwrap().members[0]
                    .brief
                    .contains("truncated 101")
            );
            req.full = true;
            req.limit = Some(999);
            let full = read_board(&host, req).await.unwrap();
            assert_eq!(full.messages.len(), 500);
            assert_eq!(full.messages[0].body.len(), 2100);
            assert_eq!(full.board.unwrap().members[0].brief.len(), 301);
            let mut status_req = SwarmStatusReq {
                session_id: Some("reader".into()),
                ..Default::default()
            };
            for full in [false, true] {
                status_req.full = full;
                let board = status(&host, status_req.clone())
                    .await
                    .unwrap()
                    .board
                    .unwrap();
                assert_eq!(board.members[0].brief.contains("truncated"), !full);
            }
        });
}

#[test]
fn budget_advances_only_through_included_messages() {
    let host = history_host(5, &"x".repeat(500));
    let req = SwarmReadReq {
        session_id: Some("reader".into()),
        after_seq: 1,
        max_bytes: Some(700),
        advance_cursor: true,
        ..Default::default()
    };
    let page = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(read_board(&host, req))
        .unwrap();
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.page.next_after_seq, Some(2));
    assert_eq!(page.board.unwrap().members[0].last_read_seq, 2);
    assert_eq!(host.board.lock().unwrap()["members"][0]["last_read_seq"], 2);
}
