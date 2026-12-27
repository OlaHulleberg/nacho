use nacho_contracts::services;
use nacho_host_local::boot_full_kernel;
use nacho_kernel::{Kernel, Payload};
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn call(kernel: &Kernel, service: &str, method: &str, input: Value) -> Result<Value> {
    let output = kernel
        .call_service(service, method, Payload::json(&input)?)
        .await?;
    Ok(output.parse_json()?)
}

async fn events(kernel: &Kernel, session: &str) -> Result<Value> {
    Ok(call(
        kernel,
        services::SESSION,
        "get_events",
        json!({"session_id":session}),
    )
    .await?["events"]
        .take())
}

use axum::{Json, Router, http::Uri, routing::get};
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn tail_is_one_request_and_backfill_is_idempotent() -> Result<()> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let server = fixture(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/events", listener.local_addr()?);
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, server).await;
    });
    let (kernel, _) = boot_full_kernel(None).await?;
    let replay = |method, input| call(&kernel, services::HTTP, method, input);
    let req = json!({"url":url,"session_id":"parent","known_head":400});
    let out = replay("replay_tail", req.clone()).await?;
    assert_eq!(
        out,
        json!({"cursor":400,"floor_seq":337,"seeded":true,"events":64})
    );
    assert_eq!(
        *seen.lock().unwrap_or_else(|e| e.into_inner()),
        ["before_seq=9223372036854775807&limit=64&max_bytes=1048576"]
    );
    for _ in 0..2 {
        let out = replay(
            "replay_before",
            json!({"url":url,"session_id":"parent","before_seq":337}),
        )
        .await?;
        assert_eq!(out["floor_seq"], 209);
    }
    assert_eq!(
        events(&kernel, "parent")
            .await?
            .as_array()
            .ok_or("events")?
            .len(),
        192
    );
    let stale = json!({"url":url,"session_id":"parent","before_seq":209});
    assert_eq!(replay("replay_before", stale).await?["events"], 0);
    let mut child =
        json!({"url":url,"session_id":"child","root_session_id":"parent","known_head":401});
    assert_eq!(replay("replay_tail", child.clone()).await?["seeded"], false);
    assert_eq!(events(&kernel, "child").await?, json!([]));
    child["known_head"] = json!(400);
    assert_eq!(replay("replay_tail", child).await?["seeded"], true);
    assert!(
        seen.lock()
            .unwrap_or_else(|e| e.into_inner())
            .last()
            .is_some_and(|q| q.ends_with("&child=child"))
    );
    task.abort();
    Ok(())
}

fn fixture(seen: Arc<Mutex<Vec<String>>>) -> Router {
    let requests = seen;
    let page = move |uri: Uri| {
        let query = uri.query().unwrap_or_default().to_owned();
        requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(query.clone());
        async move {
            let sid = if query.contains("child=child") {
                "child"
            } else {
                "parent"
            };
            let start = if query.contains("before_seq=337") {
                209
            } else {
                337
            };
            let end = if start == 337 { 401 } else { 337 };
            let events = (start..end)
                .map(|seq| {
                    json!({
                        "seq": seq, "session_id": sid, "kind": "user_message",
                        "payload": {"content": "hello"}
                    })
                })
                .collect::<Vec<_>>();
            Json(json!({
                "events": events, "has_more": true,
                "children": [{
                    "id": "child", "title": "subagent", "kind": "subagent",
                    "parent_session_id": "parent", "created_at_ms": 1, "updated_at_ms": 1
                }]
            }))
        }
    };
    let server = Router::new().route("/events", get(page));
    server.route(
        "/turn/stream",
        get(|| async {
            let event = json!({
                "type": "event",
                "event": {
                    "session_id": "parent", "seq": 401, "kind": "assistant_message",
                    "payload": {"content": "live"}
                }
            });
            let done = json!({"type":"done","seq":401,"has_children":false});
            format!("data: {event}\n\ndata: {done}\n\n")
        }),
    )
}

#[tokio::test]
async fn live_large_gap_uses_before_not_forward_replay() -> Result<()> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let server = fixture(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/turn/stream", listener.local_addr()?);
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, server).await;
    });
    let (kernel, _) = boot_full_kernel(None).await?;
    call(
        &kernel,
        services::HTTP,
        "request_stream",
        json!({"url":url,"method":"GET","session_id":"parent","protocol":"nacho-turn"}),
    )
    .await?;
    let data = events(&kernel, "parent").await?;
    assert_eq!(data[0]["seq"], 337);
    assert_eq!(data[64]["seq"], 401);
    assert_eq!(
        *seen.lock().unwrap_or_else(|e| e.into_inner()),
        ["before_seq=9223372036854775807&limit=64&max_bytes=1048576"]
    );
    task.abort();
    Ok(())
}
