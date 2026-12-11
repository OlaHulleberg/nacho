use std::error::Error;
use std::net::SocketAddr;

use axum::http::StatusCode;
use nacho_contracts::acp_remote::ListAcpRemoteRes;
use nacho_contracts::protocol::PluginToggleReq;
use nacho_contracts::services;
use nacho_contracts::storage::KvPutReq;
use nacho_host_local::{boot_full_kernel, build_router_with_token};
use nacho_kernel::{Kernel, Payload};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::net::TcpListener;

async fn call_json<Req: Serialize, Res: DeserializeOwned>(
    kernel: &Kernel,
    service: &str,
    method: &str,
    req: &Req,
) -> Result<Res, Box<dyn Error>> {
    let payload = Payload::json(req)?;
    let out = kernel.call_service(service, method, payload).await?;
    Ok(out.parse_json()?)
}

async fn spawn_router(router: axum::Router) -> Result<SocketAddr, Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok(addr)
}

async fn post_mcp(
    client: &reqwest::Client,
    addr: SocketAddr,
    session_id: &str,
    token: Option<&str>,
    body: &Value,
) -> Result<reqwest::Response, Box<dyn Error>> {
    let mut req = client
        .post(format!("http://{addr}/sessions/{session_id}/mcp"))
        .header("content-type", "application/json")
        .body(serde_json::to_string(body)?);
    if let Some(tok) = token {
        req = req.header("authorization", format!("Bearer {tok}"));
    }
    Ok(req.send().await?)
}

async fn response_json(resp: reqwest::Response) -> Result<Value, Box<dyn Error>> {
    let bytes = resp.bytes().await?;
    Ok(serde_json::from_slice(&bytes)?)
}

#[tokio::test]
async fn acp_remote_mounts_hosts_harnesses_and_enforces_scoped_mcp_tokens()
-> Result<(), Box<dyn Error>> {
    let (kernel, rpc) = boot_full_kernel(None).await?;
    let state: ListAcpRemoteRes =
        call_json(&kernel, services::ACP_REMOTE, "list", &Value::Null).await?;
    assert!(state.hosts.iter().any(|h| h.id == "http"));
    assert!(state.hosts.iter().any(|h| h.id == "boat"));
    assert!(state.harnesses.iter().any(|h| h.id == "claude"));
    assert!(state.harnesses.iter().any(|h| h.id == "codex"));
    assert!(state.harnesses.iter().any(|h| h.id == "opencode"));
    assert!(state.harnesses.iter().any(|h| h.id == "vibe"));

    let _: Value = call_json(
        &kernel,
        services::KERNEL_CONTROL,
        "disable_plugin",
        &PluginToggleReq {
            plugin_id: "nacho.acp-harness-vibe".to_owned(),
        },
    )
    .await?;
    let after_disable: ListAcpRemoteRes =
        call_json(&kernel, services::ACP_REMOTE, "list", &Value::Null).await?;
    assert!(after_disable.harnesses.iter().all(|h| h.id != "vibe"));

    let _: Value = call_json(
        &kernel,
        services::STORAGE,
        "kv_put",
        &KvPutReq {
            namespace: "mcp_turn_tokens".to_owned(),
            key: "scoped-turn-tok".to_owned(),
            value: Value::String("s1".to_owned()),
        },
    )
    .await?;

    let router = build_router_with_token(kernel, rpc, Some("master-secret".to_owned()));
    let addr = spawn_router(router).await?;
    verify_mcp_auth_and_tools(addr).await
}

async fn verify_mcp_auth_and_tools(addr: SocketAddr) -> Result<(), Box<dyn Error>> {
    let client = reqwest::Client::new();
    let init = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} });
    let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} });

    assert_eq!(
        post_mcp(&client, addr, "s1", None, &init).await?.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post_mcp(&client, addr, "s2", Some("scoped-turn-tok"), &init)
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let non_mcp = client
        .post(format!("http://{addr}/auth/ws-ticket"))
        .header("authorization", "Bearer scoped-turn-tok")
        .send()
        .await?;
    assert_eq!(non_mcp.status(), StatusCode::UNAUTHORIZED);

    let ok_init = post_mcp(&client, addr, "s1", Some("scoped-turn-tok"), &init).await?;
    assert_eq!(ok_init.status(), StatusCode::OK);
    let init_json = response_json(ok_init).await?;
    assert_eq!(init_json["result"]["serverInfo"]["name"], "nacho-session-mcp");

    let ok_tools = post_mcp(&client, addr, "s1", Some("scoped-turn-tok"), &list).await?;
    assert_eq!(ok_tools.status(), StatusCode::OK);
    let tools_json = response_json(ok_tools).await?;
    assert!(tools_json["result"]["tools"].is_array());
    Ok(())
}
