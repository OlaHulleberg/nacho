use super::*;
use axum::{
    Json, Router,
    http::{HeaderMap, Uri},
    routing::get,
};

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
    assert_eq!(uri.query(), Some("after_seq=0&limit=1&max_bytes=4194304"));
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
