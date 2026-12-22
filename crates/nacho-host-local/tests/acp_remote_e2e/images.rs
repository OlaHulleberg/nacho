use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};

async fn read_image(addr: SocketAddr) -> Result<Value, Box<dyn Error>> {
    let body = json!({
        "jsonrpc":"2.0", "id":1, "method":"tools/call",
        "params":{"name":"read_file", "arguments":{"path":"nacho-spinner.webp"}}
    });
    let resp = post_mcp(
        &reqwest::Client::new(),
        addr,
        "s1",
        Some("image-token"),
        &body,
    )
    .await?;
    response_json(resp).await
}

#[tokio::test]
async fn mcp_image_read_reaches_the_harness_and_the_conversation() -> Result<(), Box<dyn Error>> {
    let (kernel, rpc) = boot_full_kernel(None).await?;
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../assets")
        .canonicalize()?;
    let expected = STANDARD.encode(std::fs::read(root.join("nacho-spinner.webp"))?);
    let _: Value = call_json(
        &kernel,
        services::SESSION,
        "create_session",
        &json!({"id":"s1"}),
    )
    .await?;
    let _: Value = call_json(
        &kernel,
        services::PROJECTS,
        "set_session_root",
        &json!({"session_id":"s1", "root_path":root}),
    )
    .await?;
    let _: Value = call_json(
        &kernel,
        services::STORAGE,
        "kv_put",
        &json!({"namespace":"mcp_turn_tokens", "key":"image-token", "value":"s1"}),
    )
    .await?;
    let router = build_router_with_token(kernel.clone(), rpc, Some("master".into()));
    let addr = spawn_router(router).await?;
    let reply = read_image(addr).await?;
    let content = &reply["result"]["content"];
    assert_eq!(reply["result"]["isError"], false, "{}", content[0]);
    assert_eq!(content[0]["type"], "text");
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["mimeType"], "image/webp");
    assert!(content[1]["data"] == expected);
    let _: Value = call_json(
        &kernel,
        services::UI,
        "dispatch_action",
        &json!({
            "surface_id":"test", "plugin_id":"nacho.ui.shell", "service":"service.ui.shell",
            "action_id":"select_session", "payload":{"session_id":"s1"}
        }),
    )
    .await?;
    let ui: Value = call_json(
        &kernel,
        "service.ui.conversation",
        "render_ui",
        &Value::Null,
    )
    .await?;
    let tree = ui.to_string();
    assert!(tree.contains(r#""type":"image_gallery""#));
    assert_eq!(tree.matches(&expected).count(), 1);
    Ok(())
}
