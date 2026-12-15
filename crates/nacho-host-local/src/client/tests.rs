use super::*;
use axum::routing::{get, post};
use axum::{Json, Router};
use nacho_contracts::protocol::RpcRequest;
use nacho_contracts::ui::{UiActionReq, UiUpdateRes};
use serde_json::{Value, json};
use std::time::Duration;

#[test]
fn derives_ws_url_for_local_endpoints() {
    for url in [DEFAULT_LOCAL_RPC_URL, "http://127.0.0.1:7420/", "ws://127.0.0.1:7420/ws"] {
        assert_eq!(ws_url_for_local(url).as_deref(), Some("ws://127.0.0.1:7420/ws"));
    }
    assert_eq!(
        ws_url_for_local("https://nacho.local:8443/rpc").as_deref(),
        Some("wss://nacho.local:8443/ws")
    );
    assert_eq!(ws_url_for_local("invalid-url"), None);
}

#[test]
fn parses_rpc_errors_and_builds_ui_requests() {
    let req = build_rpc_request(10, "nacho/ui/snapshot", json!({}));
    assert_eq!(req.method, "nacho/ui/snapshot");
    assert_eq!(req.params, json!({}));
    let err = json!({"jsonrpc":"2.0","id":8,"error":{"code":-32000,"message":"plugin missing"}});
    assert_eq!(
        parse_rpc_response::<Value>(serde_json::from_value(err).unwrap()),
        Err(ClientError::Rpc { code: -32000, message: "plugin missing".into() })
    );
}

async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}")
}

async fn rpc(Json(req): Json<RpcRequest>) -> Json<Value> {
    let result = match req.method.as_str() {
        "nacho/ui/snapshot" => json!({"theme":{"mode":"light"}}),
        "nacho/ui/action" => json!({"ok":true,"message":"rpc-ok"}),
        "nacho/ui/update" => {
            assert_eq!(req.params, json!({"since_version":7,"include_surfaces":false}));
            return Json(json!({"jsonrpc":"2.0","error":{"code":-32601,"message":"unsupported"}}));
        }
        other => panic!("unexpected method {other}"),
    };
    Json(json!({"jsonrpc":"2.0","id":req.id,"result":result}))
}

#[tokio::test]
async fn executes_ui_snapshot_and_action_against_mock_endpoints() {
    let snapshot = || async { Json(json!({"layout":{"use_system_titlebar":true}})) };
    let action = || async { Json(json!({"ok":true,"message":"http-ok"})) };
    let router = Router::new()
        .route("/rpc", post(rpc))
        .route("/sessions/s1/ui", get(snapshot))
        .route("/sessions/s1/ui/action", post(action));
    let base_url = serve(router).await;
    let local = EndpointKind::Local(format!("{base_url}/rpc"));
    let remote = EndpointKind::RemoteHttp { base_url, session_id: "s1".into() };
    let client = NachoClient::new();
    let req = UiActionReq {
        surface_id: "s".into(),
        plugin_id: "p".into(),
        service: "svc".into(),
        action_id: "act".into(),
        payload: json!({}),
    };
    for (endpoint, expected) in [(&local, "rpc-ok"), (&remote, "http-ok")] {
        let res = client.dispatch_ui_action(endpoint, &req).await.unwrap();
        assert!(res.ok && res.message.as_deref() == Some(expected));
        let update = client.get_ui_update(endpoint, Some(7)).await.unwrap();
        let UiUpdateRes::Snapshot { snapshot } = update else { panic!("missing fallback") };
        if endpoint == &local {
            assert_eq!(snapshot.theme.mode.as_deref(), Some("light"));
        } else {
            assert_eq!(snapshot.layout.use_system_titlebar, Some(true));
        }
    }
}

#[tokio::test]
async fn remote_update_sends_only_positive_versions() {
    let update = |uri: axum::http::Uri| async move {
        let version = match uri.query() {
            Some("since=7") => 7,
            None => 0,
            _ => panic!("unexpected query {uri}"),
        };
        Json(UiUpdateRes::Unchanged { version })
    };
    let base_url = serve(Router::new().route("/sessions/s/ui/update", get(update))).await;
    let endpoint = EndpointKind::RemoteHttp { base_url, session_id: "s".into() };
    for since in [None, Some(0), Some(7)] {
        let result = NachoClient::new().get_ui_update(&endpoint, since).await.unwrap();
        assert_eq!(result, UiUpdateRes::Unchanged { version: since.unwrap_or_default() });
    }
}

#[tokio::test]
async fn authenticated_watcher_mints_a_fresh_ticket_on_reconnect() {
    let (kernel, rpc) = crate::boot_full_kernel(None).await.unwrap();
    let base = serve(crate::build_router_with_token(kernel, rpc, Some("test".into()))).await;
    let endpoint = EndpointKind::Local(format!("{base}/rpc"));
    let client = NachoClient::new().with_bearer_token(&endpoint, "test".into());
    assert!(client.token_for("http://other.example/rpc").is_none());
    let url = endpoint.ws_url().unwrap();
    let options = WatchOptions {
        retry: Duration::from_millis(5),
        max_retry: Duration::from_millis(10),
        poll: Duration::from_secs(1),
        poll_immediately: false,
    };
    let connected = tokio::sync::Notify::new();
    for _ in 0..2 {
        let watch = client.watch(Some(&url), options, |event| match event {
            WatchEvent::Connected => connected.notify_one(),
            WatchEvent::Retry => panic!("handshake failed"),
            _ => {}
        });
        tokio::select! {
            _ = watch => panic!("watch stopped"),
            _ = connected.notified() => {},
            _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("handshake timed out"),
        }
    }
}
