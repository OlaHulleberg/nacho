#[path = "reverse.rs"]
mod reverse;

use agent_client_protocol::v1::schema;

use super::*;

type TestResult<T> = Result<T, Box<dyn Error>>;

fn request(id: i64, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","method":method,"params":params,"id":id})
}

async fn start_stdio() -> TestResult<(DuplexStream, StdioReader)> {
    let (kernel, rpc) = boot_full_kernel(None).await?;
    let (mut writer, input) = tokio::io::duplex(1 << 20);
    let (output, client) = tokio::io::duplex(1 << 20);
    tokio::spawn(serve_stdio_lines(input, output, kernel, rpc));
    let mut reader = BufReader::new(client).lines();
    let init = request(
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    );
    let (response, _) = stdio_call(&mut writer, &mut reader, init).await?;
    assert_eq!(response["result"]["protocolVersion"], 1);
    assert_eq!(response["result"]["agentCapabilities"]["loadSession"], true);
    serde_json::from_value::<schema::InitializeResponse>(response["result"].clone())?;
    Ok((writer, reader))
}

async fn create(writer: &mut DuplexStream, reader: &mut StdioReader) -> TestResult<Value> {
    let new = request(2, "session/new", json!({"cwd":"/tmp","mcpServers":[]}));
    let (response, _) = stdio_call(writer, reader, new).await?;
    serde_json::from_value::<schema::NewSessionResponse>(response["result"].clone())?;
    Ok(response["result"]["sessionId"].clone())
}

async fn exchange(
    writer: &mut DuplexStream,
    reader: &mut StdioReader,
    request: Value,
) -> TestResult<(Value, Vec<Value>)> {
    writer.write_all(format!("{request}\n").as_bytes()).await?;
    let mut updates = Vec::new();
    loop {
        let message = next_stdio_line(reader).await?;
        if message["id"] == request["id"] {
            assert!(message.get("error").is_none(), "{message}");
            return Ok((message["result"].clone(), updates));
        }
        assert_eq!(message["method"], "session/update", "{message}");
        assert_eq!(
            message["params"]["sessionId"],
            request["params"]["sessionId"]
        );
        assert!(message["params"].get("topic").is_none());
        serde_json::from_value::<schema::SessionNotification>(message["params"].clone())?;
        updates.push(message["params"]["update"].clone());
    }
}

fn prompt(session: &Value) -> Value {
    request(
        3,
        "session/prompt",
        json!({
            "sessionId":session,
            "prompt":[{"type":"text","text":"Create hello.txt"}]
        }),
    )
}

#[tokio::test]
async fn v1_streams_scoped_updates_before_result_and_load_replays_user() -> TestResult<()> {
    let (mut writer, mut reader) = start_stdio().await?;
    let session = create(&mut writer, &mut reader).await?;
    let (done, updates) = exchange(&mut writer, &mut reader, prompt(&session)).await?;
    serde_json::from_value::<schema::PromptResponse>(done.clone())?;
    assert_eq!(done["stopReason"], "end_turn");
    assert!(
        updates
            .iter()
            .any(|u| u["sessionUpdate"] == "agent_message_chunk")
    );
    assert!(
        !updates
            .iter()
            .any(|u| u["sessionUpdate"] == "user_message_chunk")
    );
    let call = updates
        .iter()
        .find(|u| u["sessionUpdate"] == "tool_call")
        .ok_or("missing tool")?;
    assert!(
        updates
            .iter()
            .any(|u| u["toolCallId"] == call["toolCallId"] && u["status"] == "completed")
    );
    let params = json!({"sessionId":session,"cwd":"/tmp","mcpServers":[]});
    let load = request(4, "session/load", params.clone());
    let (loaded, history) = exchange(&mut writer, &mut reader, load).await?;
    serde_json::from_value::<schema::LoadSessionResponse>(loaded)?;
    assert_eq!(history[0]["sessionUpdate"], "user_message_chunk");
    assert_eq!(history[0]["content"]["text"], "Create hello.txt");
    assert_eq!(&history[1..], updates);
    let resume = request(5, "session/resume", params);
    let (_, history) = exchange(&mut writer, &mut reader, resume).await?;
    assert!(history.is_empty());
    Ok(())
}

#[tokio::test]
async fn v1_stdio_handles_cancel_during_prompt_without_a_notification_reply() -> TestResult<()> {
    let (mut writer, mut reader) = start_stdio().await?;
    let session = create(&mut writer, &mut reader).await?;
    let cancel = json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}});
    let lines = format!("{}\n{cancel}\n", prompt(&session));
    writer.write_all(lines.as_bytes()).await?;
    let reply = next_stdio_line(&mut reader).await?;
    assert_eq!(reply["id"], 3, "{reply}");
    assert_eq!(reply["result"]["stopReason"], "cancelled");
    let (listed, _) = exchange(
        &mut writer,
        &mut reader,
        request(4, "session/list", json!({})),
    )
    .await?;
    serde_json::from_value::<schema::ListSessionsResponse>(listed.clone())?;
    assert!(
        listed["sessions"]
            .as_array()
            .is_some_and(|items| items.iter().any(|s| s["sessionId"] == session))
    );
    Ok(())
}

#[tokio::test]
async fn websocket_negotiates_independently_of_legacy_clients() -> TestResult<()> {
    let (kernel, rpc) = boot_full_kernel(None).await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("ws://{}/ws", listener.local_addr()?);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, build_router(kernel, rpc)).await;
    });
    let (mut ws, _) = connect_async(&url).await?;
    let (mut legacy, _) = connect_async(&url).await?;
    let (init, _) = call(&mut ws, 1, "initialize", json!({"protocolVersion":1})).await?;
    assert_eq!(init["result"]["protocolVersion"], 1);
    let (old, _) = call(&mut legacy, 1, "initialize", json!({})).await?;
    assert_eq!(old["result"]["protocol_version"], "1");
    let (created, _) = call(
        &mut ws,
        2,
        "session/new",
        json!({"cwd":"/tmp","mcpServers":[]}),
    )
    .await?;
    let session = &created["result"]["sessionId"];
    ws.send(Message::Text(prompt(session).to_string().into()))
        .await?;
    let mut updates = 0;
    loop {
        let frame = next_message(&mut ws).await?;
        if frame["id"] == 3 {
            assert_eq!(frame["result"]["stopReason"], "end_turn");
            break;
        }
        assert_eq!(frame["params"]["sessionId"], *session, "{frame}");
        serde_json::from_value::<schema::SessionNotification>(frame["params"].clone())?;
        updates += 1;
    }
    assert!(updates >= 3);
    server.abort();
    Ok(())
}
