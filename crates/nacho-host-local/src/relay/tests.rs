use super::*;
use axum::{
    Router,
    body::Bytes,
    extract::{
        Path, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::get,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[derive(Clone)]
struct Server {
    sockets: mpsc::Sender<WebSocket>,
    wasm: Bytes,
    downloads: Arc<AtomicUsize>,
    digest: String,
}

fn authorized(headers: &HeaderMap) -> Result<(), StatusCode> {
    match headers.get(AUTHORIZATION) {
        Some(auth) if auth == "Bearer ndev_test" => Ok(()),
        _ => Err(StatusCode::UNAUTHORIZED),
    }
}

async fn upgrade(
    State(server): State<Server>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, StatusCode> {
    authorized(&headers)?;
    Ok(ws.on_upgrade(move |socket| async move {
        let _ = server.sockets.send(socket).await;
    }))
}

async fn download(
    State(server): State<Server>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<Bytes, StatusCode> {
    authorized(&headers)?;
    server.downloads.fetch_add(1, Ordering::SeqCst);
    if name != format!("{}.wasm", server.digest) && name != format!("{}.wasm", "0".repeat(64)) {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(server.wasm)
}

async fn write(socket: &mut WebSocket, frame: RelayFrame) {
    let text = serde_json::to_string(&frame).unwrap();
    socket.send(Message::Text(text.into())).await.unwrap();
}

async fn read(socket: &mut WebSocket) -> RelayFrame {
    loop {
        match socket.recv().await.unwrap().unwrap() {
            Message::Text(text) => return serde_json::from_slice(text.as_bytes()).unwrap(),
            Message::Ping(_) | Message::Pong(_) => {}
            other => panic!("unexpected message: {other:?}"),
        }
    }
}

async fn hello(sockets: &mut mpsc::Receiver<WebSocket>) -> WebSocket {
    let mut socket = sockets.recv().await.unwrap();
    assert_eq!(
        read(&mut socket).await,
        RelayFrame::Hello {
            device_id: "pi".into()
        }
    );
    socket
}

fn request(method: &str, payload: Payload) -> PluginCallReq {
    PluginCallReq {
        plugin_id: "probe".into(),
        service: "service.probe".into(),
        method: method.into(),
        content_type: payload.content_type,
        body_base64: STANDARD.encode(payload.body),
    }
}

async fn call(socket: &mut WebSocket, method: &str, payload: Payload) {
    write(
        socket,
        RelayFrame::Call {
            id: "server-1".into(),
            request: request(method, payload),
        },
    )
    .await;
}

fn result(id: String, payload: &Payload) -> RelayFrame {
    RelayFrame::Result {
        id,
        content_type: payload.content_type.clone(),
        body_base64: STANDARD.encode(&payload.body),
        error: None,
    }
}

async fn assert_echo(socket: &mut WebSocket, payload: &Payload) {
    call(socket, "echo", payload.clone()).await;
    assert_eq!(read(socket).await, result("server-1".into(), payload));
}

async fn assert_unloaded(socket: &mut WebSocket) {
    call(socket, "echo", Payload::empty()).await;
    let RelayFrame::Result {
        id,
        error: Some(error),
        ..
    } = read(socket).await
    else {
        panic!("probe should not be available");
    };
    assert_eq!(id, "server-1");
    assert!(error.message.contains("service.probe"));
}

async fn exercise_bridge(socket: &mut WebSocket, payload: &Payload) {
    let emit = RelayFrame::Emit {
        topic: "probe.forward".into(),
        content_type: payload.content_type.clone(),
        body_base64: STANDARD.encode(&payload.body),
    };
    call(socket, "emit_remote", Payload::json(&emit).unwrap()).await;
    assert_eq!(read(socket).await, emit);
    assert_eq!(
        read(socket).await,
        result("server-1".into(), &Payload::empty())
    );

    let mut remote = request("answer", payload.clone());
    remote.plugin_id = "remote".into();
    remote.service = "service.remote".into();
    call(socket, "call_remote", Payload::json(&remote).unwrap()).await;
    let RelayFrame::Call { id, request } = read(socket).await else {
        panic!("expected a remote call")
    };
    assert_eq!(request, remote);
    let response = Payload::json(&"remote reply").unwrap();
    write(socket, result("unrelated".into(), payload)).await;
    write(socket, result(id, &response)).await;
    assert_eq!(read(socket).await, result("server-1".into(), &response));
}

async fn exercise_event(socket: &mut WebSocket) {
    let event = Payload::json(&"updated").unwrap();
    write(
        socket,
        RelayFrame::Event {
            topic: "probe.update".into(),
            content_type: event.content_type.clone(),
            body_base64: STANDARD.encode(&event.body),
        },
    )
    .await;
    loop {
        call(socket, "read", Payload::empty()).await;
        let response = read(socket).await;
        if response == result("server-1".into(), &event) {
            break;
        }
        assert_eq!(
            response,
            result("server-1".into(), &Payload::json(&()).unwrap())
        );
        sleep(Duration::from_millis(10)).await;
    }
}

async fn verify_filtering(server: &Server, socket: &mut WebSocket) -> PluginRecord {
    let plugin = PluginRecord {
        plugin_id: "probe".into(),
        version: "1".into(),
        sha256: server.digest.clone(),
        size_bytes: server.wasm.len() as u64,
        scope: PluginScope::Client,
        provides: vec!["service.probe".into()],
        requires: vec!["service.storage".into()],
        events: vec!["probe.update".into()],
        enabled: true,
        device_id: Some("pi".into()),
    };
    let ignored = vec![
        PluginRecord {
            enabled: false,
            ..plugin.clone()
        },
        PluginRecord {
            scope: PluginScope::Singleton,
            ..plugin.clone()
        },
        PluginRecord {
            device_id: Some("other".into()),
            ..plugin.clone()
        },
    ];
    write(socket, RelayFrame::Plugins { plugins: ignored }).await;
    assert_unloaded(socket).await;
    assert_eq!(server.downloads.load(Ordering::SeqCst), 0);
    let invalid = PluginRecord {
        sha256: "0".repeat(64),
        ..plugin.clone()
    };
    write(
        socket,
        RelayFrame::Plugins {
            plugins: vec![invalid],
        },
    )
    .await;
    assert_unloaded(socket).await;
    plugin
}

async fn exercise(server: Server, mut sockets: mpsc::Receiver<WebSocket>) {
    let mut socket = hello(&mut sockets).await;
    let plugin = verify_filtering(&server, &mut socket).await;
    let install = RelayFrame::Plugins {
        plugins: vec![plugin],
    };
    write(&mut socket, install.clone()).await;
    let payload = Payload {
        content_type: "application/octet-stream".into(),
        body: vec![0, 255, 42],
    };
    assert_echo(&mut socket, &payload).await;
    exercise_bridge(&mut socket, &payload).await;
    exercise_event(&mut socket).await;
    socket.send(Message::Close(None)).await.unwrap();
    let mut socket = hello(&mut sockets).await;
    write(&mut socket, install).await;
    assert_echo(&mut socket, &payload).await;
    assert_eq!(server.downloads.load(Ordering::SeqCst), 2);
    write(&mut socket, RelayFrame::Plugins { plugins: vec![] }).await;
    assert_unloaded(&mut socket).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_relay() {
    let wasm = crate::wasm::tests::core_guest();
    let (tx, rx) = mpsc::channel(1);
    let server = Server {
        sockets: tx,
        digest: sha256_hex(wasm),
        wasm: Bytes::from_static(wasm),
        downloads: Arc::default(),
    };
    let router = Router::new()
        .route("/devices/ws", get(upgrade))
        .route("/devices/plugins/{name}", get(download))
        .with_state(server.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http:/{}{}", '/', listener.local_addr().unwrap());
    let client = RelayClient::new(&url, "ndev_test", "pi".into()).unwrap();
    let (stop, stopped) = oneshot::channel();
    let shutdown = async {
        stopped.await.unwrap();
        Ok(())
    };
    let scenario = async {
        exercise(server, rx).await;
        stop.send(()).unwrap();
    };
    let run = async {
        let (result, ()) = tokio::join!(client.run(None, shutdown), scenario);
        result.unwrap();
    };
    tokio::select! {
        result = axum::serve(listener, router) => panic!("server exited: {result:?}"),
        result = timeout(Duration::from_secs(180), run) => result.unwrap(),
    }
}
