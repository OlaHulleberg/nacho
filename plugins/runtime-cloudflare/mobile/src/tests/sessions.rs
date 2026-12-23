use super::Worker;
use serde_json::{Value, json};

#[tokio::test]
async fn creates_random_thread_then_archives_and_restores_via_session_service() {
    let worker = Worker::new().await;
    let serve = async {
        let request = worker.next().await;
        let id = request.body["id"].as_str().unwrap().to_owned();
        assert_eq!(id.strip_prefix("thread-").unwrap().len(), 32);
        assert_eq!(
            request.path,
            format!("POST /sessions/{id}/service/service.session/create_session")
        );
        assert_eq!(request.body, json!({"id":id,"title":"First"}));
        request.json(json!({"id":id,"title":"First"})).await;
        for archived in [true, false] {
            let path = format!("POST /sessions/{id}/service/service.session/set_archived");
            let request = worker.request(&path).await;
            assert_eq!(request.body, json!({"id":id,"archived":archived}));
            request
                .json(json!({"id":id,"title":"First","archived":archived}))
                .await;
        }
        id
    };
    let use_client = async {
        let id = worker.client.create("First").await.unwrap();
        worker.client.archive(&id, true).await.unwrap();
        worker.client.archive(&id, false).await.unwrap();
        id
    };
    let (id, actual) = tokio::join!(use_client, serve);
    assert_eq!(id, actual);
}

fn event(seq: u64) -> Value {
    json!({"seq":seq,"session_id":"t","kind":"user_message","payload":{"content":"Hello"}})
}

#[tokio::test]
async fn history_pages_from_exclusive_cursor_without_merging_child_sessions() {
    let worker = Worker::new().await;
    let serve = async {
        let page: Vec<_> = (11..=138).map(event).collect();
        worker
            .request("GET /sessions/t/events?after_seq=10&limit=128")
            .await
            .json(json!({"events":page}))
            .await;
        worker
            .request("GET /sessions/t/events?after_seq=138&limit=128")
            .await
            .json(json!({"events":[event(140)],"children":[{"id":"child"}]}))
            .await;
    };
    let (result, ()) = tokio::join!(worker.client.events("t", 10), serve);
    let events = result.unwrap();
    assert_eq!(events.len(), 129);
    assert_eq!(events[0].seq, 11);
    assert_eq!(events[128].seq, 140);
}

#[tokio::test]
async fn rejects_wrong_session_and_non_advancing_pages() {
    let worker = Worker::new().await;
    let mut child = event(2);
    child["session_id"] = json!("child");
    for events in [vec![event(1)], vec![event(2), event(2)], vec![child]] {
        let serve = async {
            worker
                .request("GET /sessions/t/events?after_seq=1&limit=128")
                .await
                .json(json!({"events":events}))
                .await;
        };
        let (result, ()) = tokio::join!(worker.client.events("t", 1), serve);
        assert!(result.is_err());
    }
}

#[tokio::test]
async fn rejects_unsafe_or_reserved_routes_before_requesting() {
    let worker = Worker::new().await;
    for id in [
        "",
        "a/b",
        ".",
        "..",
        "ui",
        "sandbox-pool",
        "account-v1",
        "a%2fb",
        "a\nb",
    ] {
        assert!(worker.client.status(id).await.is_err());
    }
}

#[tokio::test]
async fn stop_and_steer_use_loop_contracts() {
    let worker = Worker::new().await;
    let serve = async {
        worker
            .request("GET /sessions/t/turn/status")
            .await
            .json(json!({
                "session_id":"t","running":true,"step":5,"detail":"Working"
            }))
            .await;
        let steer = worker
            .request("POST /sessions/t/service/service.loop/steer")
            .await;
        assert_eq!(
            steer.body,
            json!({"session_id":"t","content":"focus","visible":true})
        );
        steer.json(json!({"queued":1})).await;
        let cancel = worker
            .request("POST /sessions/t/service/service.loop/cancel_turn")
            .await;
        assert_eq!(cancel.body, json!({"session_id":"t"}));
        cancel.json(Value::Null).await;
    };
    let use_client = async {
        assert!(worker.client.status("t").await.unwrap().running);
        worker.client.steer("t", "focus").await.unwrap();
        worker.client.stop("t").await.unwrap();
    };
    tokio::join!(use_client, serve);
}

#[tokio::test]
async fn rejects_redirects_and_wrong_status_subject() {
    let worker = Worker::new().await;
    let serve = async {
        worker
            .request("GET /sessions/t/turn/status")
            .await
            .respond(
                "307 Temporary Redirect\r\nLocation: /other",
                "text/plain",
                "private",
            )
            .await;
        worker
            .request("GET /sessions/t/turn/status")
            .await
            .json(json!({"session_id":"other","running":true,"step":0}))
            .await;
    };
    let use_client = async {
        let err = worker.client.status("t").await.unwrap_err().to_string();
        assert!(err.contains("redirects") && !err.contains("private"));
        assert!(worker.client.status("t").await.is_err());
    };
    tokio::join!(use_client, serve);
}
