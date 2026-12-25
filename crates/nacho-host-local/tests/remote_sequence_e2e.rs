use nacho_contracts::services;
use nacho_host_local::boot_full_kernel;
use nacho_kernel::{Kernel, Payload};
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const RUNTIME: &str = "service.runtime.cloudflare";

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

async fn snapshot(kernel: &Kernel) -> Result<Value> {
    let usage = call(kernel, services::USAGE, "get_summary", Value::Null).await?;
    Ok(json!({
        "root":events(kernel, "parent").await?,
        "child":events(kernel, "child").await?,
        "input":usage["input_tokens"],"output":usage["output_tokens"]
    }))
}

async fn local_only(kernel: &Kernel) -> Result<()> {
    call(
        kernel,
        services::SESSION,
        "append_event",
        json!({
            "session_id":"parent","kind":"local_only","payload":"keep"
        }),
    )
    .await?;
    call(
        kernel,
        services::STORAGE,
        "kv_put",
        json!({
            "namespace":"fixture","key":"keep","value":true
        }),
    )
    .await?;
    Ok(())
}

async fn assert_storage(kernel: &Kernel) -> Result<()> {
    let list = |namespace| {
        call(
            kernel,
            services::STORAGE,
            "kv_list",
            json!({"namespace":namespace}),
        )
    };
    let entries = list("runtime_cf").await?;
    for entry in entries["entries"].as_array().ok_or("entries")? {
        let key = entry["key"].as_str().ok_or("key")?;
        assert!(
            !["acp_pool_sync_fp:", "pool_sync_fp:", "sync_fp:", "synced:"]
                .iter()
                .any(|prefix| key.starts_with(prefix))
        );
    }
    let cursors = list("remote_event_cursor").await?;
    assert_eq!(cursors["entries"].as_array().ok_or("cursors")?.len(), 2);
    assert_eq!(
        list("fixture").await?["entries"],
        json!([{"key":"keep","value":true}])
    );
    let log = call(
        kernel,
        services::STORAGE,
        "log_read",
        json!({"stream":"injected"}),
    )
    .await?;
    assert_eq!(log["entries"], json!([]));
    Ok(())
}

#[tokio::test]
#[ignore = "Run via worker/prebuilt/sequence.mjs against the built Miniflare Worker"]
async fn reconnect_miniflare() -> Result<()> {
    let url = std::env::var("NACHO_TEST_SEQUENCE_URL")?;
    assert!(url.starts_with("http://127.0.0.1:"));
    let token = std::env::var("NACHO_TEST_SEQUENCE_TOKEN")?;
    let device_id = std::env::var("NACHO_TEST_SEQUENCE_DEVICE_ID")?;
    let path = std::env::temp_dir().join(format!("nacho-sequence-{}.sqlite", getrandom::u64()?));
    let (kernel, _) = boot_full_kernel(Some(&path)).await?;
    call(
        &kernel,
        services::STORAGE,
        "kv_put",
        json!({
            "namespace":"runtime_cf","key":"config",
            "value":{"account":"test","worker_url":url,"device_id":device_id,"api_token":token,"worker_api":6}
        }),
    )
    .await?;
    local_only(&kernel).await?;
    let turn = call(&kernel, RUNTIME, "run_turn", json!({
        "session_id":"parent","prompt":"once","model_config":{"provider":"acp:codex","model":"codex"}
    })).await?;
    assert_eq!(turn["phase"]["phase"], "completed", "{turn}");
    let first = snapshot(&kernel).await?;
    assert_eq!(first["input"], 23, "{first}");
    assert_eq!(first["output"], 7);
    assert_eq!(
        first["root"].as_array().ok_or("parent")?.len(),
        5,
        "{first}"
    );
    assert_eq!(first["root"][0]["payload"], "keep");
    assert_eq!(first["root"][1]["payload"]["content"], "once");
    assert_eq!(first["root"][2]["kind"], "agent_activity");
    assert_eq!(first["root"][2]["payload"]["data"]["title"], "Replay once");
    assert_eq!(first["root"][3]["payload"]["content"], "finished");
    assert_eq!(first["root"][4]["kind"], "context_updated");
    assert_eq!(first["root"][4]["payload"]["prompt_tokens"], 31);
    assert_eq!(first["root"][4]["payload"]["context_window"], 100);
    assert_eq!(first["child"].as_array().ok_or("child")?.len(), 2);
    assert_eq!(first["child"][0]["payload"]["content"], "child question");
    assert_eq!(first["child"][1]["payload"]["content"], "child answer");
    assert_storage(&kernel).await?;
    drop(kernel);
    let (restarted, _) = boot_full_kernel(Some(&path)).await?;
    call(
        &restarted,
        RUNTIME,
        "resume",
        json!({"session_id":"parent"}),
    )
    .await?;
    assert_eq!(snapshot(&restarted).await?, first);
    assert_storage(&restarted).await?;
    drop(restarted);
    std::fs::remove_file(path)?;
    Ok(())
}

#[tokio::test]
async fn paginated_replay_stops_at_a_hole_and_retries_from_last_commit() -> Result<()> {
    use axum::{Json, Router, http::Uri, routing::get};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let hole = Arc::new(AtomicBool::new(true));
    let missing = hole.clone();
    let page = move |uri: Uri| {
        let hole = missing.clone();
        async move {
            let parameter = |key| {
                uri.query()
                    .unwrap_or_default()
                    .split('&')
                    .filter_map(|q| q.split_once('='))
                    .find(|(k, _)| *k == key)
                    .and_then(|(_, v)| v.parse::<u64>().ok())
                    .unwrap_or_default()
            };
            let start = parameter("after_seq") + 1;
            let end = (start + parameter("limit")).min(260);
            let events = (start..end)
                .filter(|i| *i != 258 || !hole.load(Ordering::SeqCst))
                .map(|i| json!({"seq":i,"session_id":"parent","kind":"message","payload":i}))
                .collect::<Vec<_>>();
            Json(json!({"events":events}))
        }
    };
    let server = Router::new().route("/events", get(page));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/events", listener.local_addr()?);
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, server).await;
    });
    let (kernel, _) = boot_full_kernel(None).await?;
    let replay = || {
        call(
            &kernel,
            services::HTTP,
            "replay_session",
            json!({
                "session_id":"parent","url":url,"headers":{}
            }),
        )
    };
    assert!(replay().await.is_err());
    let partial = events(&kernel, "parent").await?;
    assert_eq!(partial.as_array().ok_or("partial")?.len(), 257);
    hole.store(false, Ordering::SeqCst);
    replay().await?;
    replay().await?;
    let full = events(&kernel, "parent").await?;
    assert_eq!(full.as_array().ok_or("full")?.len(), 259);
    for (index, entry) in full.as_array().ok_or("events")?.iter().enumerate() {
        assert_eq!(entry["payload"], index + 1);
    }
    task.abort();
    Ok(())
}

#[tokio::test]
async fn byte_capped_replay_continues_when_has_more_is_true() -> Result<()> {
    use axum::{Json, Router, http::Uri, routing::get};

    let page = move |uri: Uri| async move {
        let parameter = |key| {
            uri.query()
                .unwrap_or_default()
                .split('&')
                .filter_map(|q| q.split_once('='))
                .find(|(k, _)| *k == key)
                .and_then(|(_, v)| v.parse::<u64>().ok())
                .unwrap_or_default()
        };
        assert!(parameter("max_bytes") > 0);
        let start = parameter("after_seq") + 1;
        let total = 7u64;
        let end = (start + 2).min(total + 1);
        let events = (start..end)
            .map(|i| json!({"seq":i,"session_id":"parent","kind":"message","payload":i}))
            .collect::<Vec<_>>();
        let has_more = end <= total;
        Json(json!({"events":events,"has_more":has_more}))
    };
    let server = Router::new().route("/events", get(page));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/events", listener.local_addr()?);
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, server).await;
    });
    let (kernel, _) = boot_full_kernel(None).await?;
    call(
        &kernel,
        services::HTTP,
        "replay_session",
        json!({"session_id":"parent","url":url,"headers":{}}),
    )
    .await?;
    let full = events(&kernel, "parent").await?;
    let items = full.as_array().ok_or("events")?;
    assert_eq!(items.len(), 7);
    for (index, entry) in items.iter().enumerate() {
        assert_eq!(entry["payload"], index + 1);
    }
    task.abort();
    Ok(())
}
