use super::{Worker, ui::context};
use crate::Error;
use flate2::{Compression, write::GzEncoder};
use nacho_contracts::ui::UiActionReq;
use serde_json::json;
use std::{
    io::Write,
    time::{Duration, SystemTime},
};

fn gzip(source: &[u8]) -> Vec<u8> {
    let mut writer = GzEncoder::new(Vec::new(), Compression::fast());
    writer.write_all(source).unwrap();
    writer.finish().unwrap()
}

fn transcript() -> Vec<u8> {
    let text = "A message with a review of changes in the current conversation before a pull request. Which files changed and what did the tests report? Keep the keyboard and conversation visible on the phone during updates.";
    let words = text.split_whitespace().collect::<Vec<_>>();
    let mut seed = 7_u32;
    let children = (0..250)
        .map(|index| {
            let line = (0..40)
                .map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    words[(seed >> 8) as usize % words.len()]
                })
                .collect::<Vec<_>>()
                .join(" ");
            json!({"type":"text","value":format!("Message {index}: {line}")})
        })
        .collect::<Vec<_>>();
    serde_json::to_vec(&json!({"version":301,"root":{"type":"column","children":children}}))
        .unwrap()
}

#[tokio::test]
async fn plain_and_compressed_snapshots_match() {
    let worker = Worker::new().await;
    let plain = transcript();
    let compressed = gzip(&plain);
    eprintln!(
        "Synthetic 250-message snapshot: {} bytes plain, {} gzip",
        plain.len(),
        compressed.len()
    );
    assert!(compressed.len() < plain.len() / 2);
    let serve = async {
        for (header, body) in [
            ("Content-Type: application/json", &plain),
            ("Content-Encoding: gzip", &compressed),
        ] {
            worker
                .request("GET /ui/device")
                .await
                .bytes("200 OK", header, body)
                .await;
        }
    };
    let read = async {
        let first = worker.client.get_ui_snapshot(&context()).await.unwrap();
        let second = worker.client.get_ui_snapshot(&context()).await.unwrap();
        assert!(first == second);
    };
    tokio::join!(serve, read);
}

#[tokio::test]
async fn decoded_body_limit_still_applies() {
    let worker = Worker::new().await;
    let body = gzip(&vec![b' '; 32 * 1024 * 1024 + 1]);
    let serve = async {
        worker
            .request("GET /ui/device")
            .await
            .bytes("200 OK", "Content-Encoding: gzip", &body)
            .await;
    };
    let client = context();
    let (_, result) = tokio::join!(serve, worker.client.get_ui_snapshot(&client));
    assert!(result.unwrap_err().to_string().contains("too large"));
}

#[tokio::test]
async fn only_a_new_read_recovers_from_a_transient_gateway_error() {
    let worker = Worker::new().await;
    let serve = async {
        worker
            .request("GET /ui/device")
            .await
            .respond("502 Bad Gateway", "text/html", "private")
            .await;
        worker
            .request("GET /ui/device")
            .await
            .json(json!({"version":8,"root":{"type":"spacer"}}))
            .await;
    };
    let read = async {
        let err = worker.client.get_ui_snapshot(&context()).await.unwrap_err();
        assert!(err.is_transient());
        assert!(err.to_string().contains("502"));
        assert!(!err.to_string().contains("private"));
        assert_eq!(
            worker
                .client
                .get_ui_snapshot(&context())
                .await
                .unwrap()
                .version,
            8
        );
    };
    tokio::join!(serve, read);
}

#[tokio::test]
async fn retry_after_is_shared_by_updates_and_manual_snapshot_retries() {
    for (status, wait) in [
        ("429 Too Many Requests", "60".to_owned()),
        (
            "503 Service Unavailable",
            httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(60)),
        ),
    ] {
        let worker = Worker::new().await;
        let serve = async {
            worker
                .request("GET /ui/device/update?since=8")
                .await
                .bytes(status, &format!("Retry-After: {wait}"), b"")
                .await;
        };
        let request = async {
            let result = worker.client.get_ui_update(Some(8), &context()).await;
            assert!(matches!(result, Err(Error::RetryAfter(_))));
            let result = worker.client.clone().get_ui_snapshot(&context()).await;
            assert!(matches!(result, Err(Error::RetryAfter(_))));
        };
        tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(serve, request);
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn timeout_is_bounded_and_does_not_retry_inside_the_transport() {
    let worker = Worker::new().await;
    let stall = async {
        let _request = worker.request("GET /ui/device").await;
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(21)).await;
        std::future::pending::<()>().await;
    };
    let client = context();
    tokio::select! {
        _ = stall => unreachable!(),
        result = worker.client.get_ui_snapshot(&client) => assert!(matches!(result, Err(Error::Timeout))),
    }
    tokio::time::resume();
    assert!(
        tokio::time::timeout(Duration::from_millis(40), worker.listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn transient_action_failure_never_replays_the_post() {
    let worker = Worker::new().await;
    let action = UiActionReq {
        surface_id: "surface".into(),
        plugin_id: "example".into(),
        service: "service.example".into(),
        action_id: "send".into(),
        payload: json!({}),
    };
    let serve = async {
        worker
            .request("POST /ui/device/action")
            .await
            .respond("503 Unavailable", "text/plain", "private")
            .await;
    };
    let client = context();
    let (_, result) = tokio::join!(serve, worker.client.dispatch_ui_action(&action, &client));
    assert!(matches!(result, Err(Error::Http(503))));
    assert!(
        tokio::time::timeout(Duration::from_millis(40), worker.listener.accept())
            .await
            .is_err()
    );
}

async fn paced_snapshot(delays: &[u64]) -> Result<u64, Error> {
    use tokio::io::AsyncWriteExt;
    let worker = Worker::new().await;
    let serve = async {
        let mut request = worker.request("GET /ui/device").await;
        let body = br#"{"version":9,"root":{"type":"spacer"}}"#;
        let length = body.len() + delays.len();
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n");
        request.socket.write_all(head.as_bytes()).await.unwrap();
        tokio::time::pause();
        for &seconds in delays {
            request.socket.write_all(b" ").await.unwrap();
            tokio::time::sleep(Duration::from_secs(seconds)).await;
        }
        request.socket.write_all(body).await.unwrap();
        std::future::pending::<()>().await;
    };
    let client = context();
    let result = tokio::select! {
        _ = serve => unreachable!(),
        result = worker.client.get_ui_snapshot(&client) => result,
    };
    tokio::time::resume();
    result.map(|response| response.version)
}

#[tokio::test]
async fn reads_bound_idle_time_not_progress_but_keep_the_overall_deadline() {
    assert_eq!(paced_snapshot(&[12, 12, 12]).await.unwrap(), 9);
    assert!(matches!(paced_snapshot(&[21]).await, Err(Error::Timeout)));
    assert!(matches!(
        paced_snapshot(&[12; 6]).await,
        Err(Error::Timeout)
    ));
}
