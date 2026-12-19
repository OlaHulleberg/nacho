use super::*;
use axum::{
    Json, Router,
    body::Body,
    http::{HeaderMap, Uri},
    routing::get,
};
use futures_util::stream;
use tokio::sync::Notify;

async fn serve(app: Router) -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(format!("http://{addr}"))
}

fn watch(base: &str) -> Value {
    json!({
        "key":"live", "transport":"sse", "protocol":"nacho-turn", "session_id":"s",
        "url":format!("{base}/s/turn/stream?watch=1#cursor"), "headers":{"x-test":"yes"}
    })
}

async fn state(client: &Client, stream: bool, watch: bool) -> Result {
    let state = client
        .call("stream_state", json!({"session_id":"s"}))
        .await?;
    assert_eq!(state, json!({"active_stream":stream,"active_watch":watch}));
    Ok(())
}

async fn stored(client: &Client, namespace: &str) -> Result<Value> {
    let req = Payload::json(&json!({"key":"s","namespace":namespace}))?;
    let res = client
        .ctx
        .call_service(services::STORAGE, "kv_get", req)
        .await?;
    Ok(res.parse_json::<Value>()?["value"].take())
}

async fn init() -> Result<(Kernel, Client)> {
    let (kernel, client) = setup().await?;
    kernel
        .register_plugin(
            Arc::new(SqliteStoragePlugin::in_memory()?),
            Payload::empty(),
        )
        .await?;
    kernel
        .register_plugin(
            Arc::new(session_log::SessionLogNativePlugin::new()),
            Payload::empty(),
        )
        .await?;
    Ok((kernel, client))
}

fn frame(value: Value) -> String {
    format!("data: {value}\n\n")
}

async fn page(uri: Uri, headers: HeaderMap) -> Json<Value> {
    assert_eq!(uri.query(), Some("after_seq=0&limit=1"));
    assert_eq!(headers["x-test"], "yes");
    Json(json!({"events":[{"session_id":"s","seq":1,"kind":"message","payload":"from replay"}]}))
}

fn snapshot() -> Value {
    json!({
        "type":"snapshot","seq":1,"status":{"session_id":"s","running":true,"step":7},
        "drafts":{"s":"new"},"exec_drafts":{"s":{"call_id":"one","text":"start","backend":"shell"}}
    })
}

#[tokio::test]
async fn snapshot_replays_to_sequence_replaces_drafts_and_appends_live_frames() -> Result {
    let (kernel, mut client) = init().await?;
    let stream = || async {
        [
            frame(json!({"type":"delta","delta":"discard"})),
            frame(json!({"type":"exec_output","chunk":"discard"})),
            frame(snapshot()),
            frame(json!({"type":"delta","delta":"!"})),
            frame(json!({"type":"exec_output","call_id":"one","chunk":" end"})),
            frame(json!({"type":"done"})),
        ]
        .concat()
    };
    let app = Router::new()
        .route("/s/turn/stream", get(stream))
        .route("/s/events", get(page));
    let base = serve(app).await?;
    let generation = client.call("watch", watch(&base)).await?["generation"].take();
    assert_eq!(client.event("open", &generation).await?["status"], 200);
    let close = client.event("closed", &generation).await?;
    assert_eq!(close["terminal"], "done", "{close}");
    state(&client, false, false).await?;
    assert_eq!(stored(&client, "loop_status").await?["step"], 7);
    assert_eq!(stored(&client, "loop_stream").await?, "new!");
    assert_eq!(
        stored(&client, "exec_stream").await?,
        json!({"call_id":"one","text":"start end","backend":"shell"})
    );
    let req = Payload::json(&json!({"session_id":"s"}))?;
    let log: Value = kernel
        .call_service(services::SESSION, "get_events", req)
        .await?
        .parse_json()?;
    assert_eq!(log["events"][0]["payload"], "from replay");
    Ok(())
}

#[tokio::test]
async fn empty_snapshot_removes_previous_drafts_and_reports_terminal_error() -> Result {
    let (_kernel, mut client) = init().await?;
    let stream = || async {
        let mut empty = snapshot();
        empty["drafts"] = json!({});
        empty["exec_drafts"] = json!({});
        [
            frame(snapshot()),
            frame(empty),
            frame(json!({"type":"error","message":"stopped"})),
        ]
        .concat()
    };
    let app = Router::new()
        .route("/s/turn/stream", get(stream))
        .route("/s/events", get(page));
    let base = serve(app).await?;
    let generation = client.call("watch", watch(&base)).await?["generation"].take();
    client.event("open", &generation).await?;
    let close = client.event("closed", &generation).await?;
    assert_eq!(close["terminal"], "error", "{close}");
    assert_eq!(close["error"], "stopped");
    assert!(stored(&client, "loop_stream").await?.is_null());
    assert!(stored(&client, "exec_stream").await?.is_null());
    Ok(())
}

#[tokio::test]
async fn passive_stream_ignores_local_cancel_and_ends_on_idle_before_eof() -> Result {
    let (kernel, mut client) = init().await?;
    let put = Payload::json(&json!({"namespace":"loop_cancel","key":"s","value":true}))?;
    kernel
        .call_service(services::STORAGE, "kv_put", put)
        .await?;
    let idle = || async {
        let frames = stream::once(async {
            tokio::time::sleep(Duration::from_millis(350)).await;
            Ok::<_, std::io::Error>(frame(json!({"type":"idle"})))
        });
        Body::from_stream(futures_util::StreamExt::chain(frames, stream::pending()))
    };
    let base = serve(Router::new().route("/s/turn/stream", get(idle))).await?;
    let generation = client.call("watch", watch(&base)).await?["generation"].take();
    client.event("open", &generation).await?;
    assert_eq!(
        client.event("closed", &generation).await?["terminal"],
        "idle"
    );
    assert_eq!(stored(&client, "loop_cancel").await?, true);
    Ok(())
}

#[tokio::test]
async fn initiating_stream_supersedes_passive_and_releases_writer_on_completion() -> Result {
    let (kernel, mut client) = init().await?;
    let put = Payload::json(&json!({"namespace":"loop_stream","key":"s","value":"keep"}))?;
    kernel
        .call_service(services::STORAGE, "kv_put", put)
        .await?;
    let release = Arc::new(Notify::new());
    let gate = release.clone();
    let route = get(|| async { Body::from_stream(stream::pending::<std::io::Result<String>>()) })
        .post(move || async move {
            gate.notified().await;
            frame(json!({"type":"done"}))
        });
    let base = serve(Router::new().route("/s/turn/stream", route)).await?;
    let request = watch(&base);
    let generation = client.call("watch", request.clone()).await?["generation"].take();
    client.event("open", &generation).await?;
    state(&client, false, true).await?;
    let input = Payload::json(&json!({
        "session_id":"s","protocol":"nacho-turn","method":"POST","url":request["url"]
    }))?;
    let writer = tokio::spawn(async move {
        kernel
            .call_service(services::HTTP, "request_stream", input)
            .await
    });
    assert_eq!(
        client.event("closed", &generation).await?["reason"],
        "superseded"
    );
    state(&client, true, false).await?;
    assert!(stored(&client, "loop_cancel").await?.is_null());
    assert_eq!(stored(&client, "loop_stream").await?, "keep");
    assert_eq!(
        client.call("watch", request).await?,
        json!({"active_writer":true,"generation":0})
    );
    release.notify_one();
    let response = timeout(WAIT, writer).await???.parse_json::<Value>()?;
    assert_eq!(response["body"], frame(json!({"type":"done"})));
    state(&client, false, false).await
}

#[tokio::test]
async fn completing_one_call_preserves_other_pending_and_replayed_output() -> Result {
    let (_kernel, mut client) = init().await?;
    let stream = || async {
        [
            frame(snapshot()),
            frame(json!({"type":"exec_output","call_id":"two","chunk":"keep"})),
            frame(json!({"type":"exec_output","call_id":"one","chunk":"discard"})),
            frame(json!({"type":"event","event":{
                "session_id":"s","seq":2,"kind":"tool_result",
                "payload":{"call_id":"one","result":{"ok":true}}
            }})),
            frame(json!({"type":"exec_output","call_id":"two","chunk":" going"})),
            frame(json!({"type":"done"})),
        ]
        .concat()
    };
    let app = Router::new()
        .route("/s/turn/stream", get(stream))
        .route("/s/events", get(page));
    let base = serve(app).await?;
    let generation = client.call("watch", watch(&base)).await?["generation"].take();
    client.event("open", &generation).await?;
    let close = client.event("closed", &generation).await?;
    assert_eq!(close["terminal"], "done", "{close}");
    assert_eq!(
        stored(&client, "exec_stream").await?,
        json!({"call_id":"two","text":"keep going","backend":null})
    );
    Ok(())
}
