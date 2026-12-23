use super::*;

async fn tool(
    addr: SocketAddr,
    id: &str,
    name: &str,
    arguments: Value,
) -> Result<Vec<Value>, Box<dyn Error>> {
    let request = json!({
        "jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{"name":name,"arguments":arguments}
    });
    let client = reqwest::Client::new();
    let result = response_json(post_mcp(&client, addr, id, Some(id), &request).await?).await?;
    assert_eq!(result["result"]["isError"], false, "{result}");
    Ok(serde_json::from_value(result["result"]["content"].clone())?)
}

#[tokio::test]
async fn mcp_appends_current_unread_count_until_the_recipient_reads() -> Result<(), Box<dyn Error>> {
    let (kernel, rpc) = boot_full_kernel(None).await?;
    for id in ["sender", "recipient"] {
        let _: Value = call_json(&kernel, services::SESSION, "create_session", &json!({"id":id})).await?;
        kv_put(&kernel, "mcp_turn_tokens", id, json!(id)).await?;
    }
    kv_put(&kernel, "loop_status", "recipient", json!({"running":true})).await?;
    let router = build_router_with_token(kernel.clone(), rpc, Some("master".into()));
    let addr = spawn_router(router).await?;
    for count in 1..=2 {
        let send = json!({"thread_id":"recipient", "message":format!("private {count}"), "mode":"restart"});
        assert_eq!(tool(addr, "sender", "send_to_thread", send).await?.len(), 1);
        let reply = tool(addr, "recipient", "list_threads", json!({})).await?;
        assert_eq!(reply.len(), 2);
        let notice = reply[1]["text"].as_str().ok_or("missing notice")?;
        assert!(notice.contains(&format!("{count} unread")) && notice.contains("read_mailbox"));
        assert!(!notice.contains("private"));
    }
    let read = tool(addr, "recipient", "read_mailbox", json!({})).await?;
    assert_eq!(read.len(), 1);
    let mail: Value = serde_json::from_str(read[0]["text"].as_str().ok_or("missing messages")?)?;
    assert_eq!(mail["messages"][0]["message"], "private 1");
    assert_eq!(mail["messages"][1]["message"], "private 2");
    assert_eq!(tool(addr, "recipient", "list_threads", json!({})).await?.len(), 1);
    assert_eq!(kv_get(&kernel, "loop_cancel", "recipient").await?, None);
    assert_eq!(kv_get(&kernel, "loop_inbox", "recipient").await?, None);
    Ok(())
}
