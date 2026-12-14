use super::*;
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio::time::{advance, pause, resume};
use tokio_tungstenite::tungstenite::{
    Message,
    handshake::server::{Callback, ErrorResponse, Request, Response},
    protocol::{CloseFrame, frame::coding::CloseCode},
};
use tokio_tungstenite::{WebSocketStream, accept_hdr_async};

type Peer = WebSocketStream<TcpStream>;

struct CheckHeaders;

impl Callback for CheckHeaders {
    fn on_request(
        self,
        req: &Request,
        res: Response,
    ) -> std::result::Result<Response, ErrorResponse> {
        assert_eq!(req.headers()["x-test"], "yes");
        Ok(res)
    }
}

async fn connect(client: &Client) -> Result<(Peer, Value)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let request = json!({
        "url":format!("ws://{}/socket",listener.local_addr()?),
        "key":"live","transport":"websocket","headers":{"x-test":"yes"}
    });
    let generation = client.call("watch", request).await?["generation"].take();
    let (tcp, _) = timeout(WAIT, listener.accept()).await??;
    let peer = accept_hdr_async(tcp, CheckHeaders).await?;
    Ok((peer, generation))
}

async fn advance_seconds(seconds: u64) {
    pause();
    advance(Duration::from_secs(seconds)).await;
    resume();
}

#[tokio::test]
async fn messages_control_frames_and_peer_close() -> Result {
    let (_kernel, mut client) = setup().await?;
    let (mut peer, generation) = connect(&client).await?;
    assert_eq!(client.event("open", &generation).await?["status"], 101);
    peer.send(Message::Ping("peer".into())).await?;
    assert_eq!(
        timeout(WAIT, peer.next()).await?.ok_or("pong")??,
        Message::Pong("peer".into())
    );
    for _ in 0..2 {
        advance_seconds(26).await;
        assert!(matches!(
            timeout(WAIT, peer.next()).await?,
            Some(Ok(Message::Ping(_)))
        ));
        peer.flush().await?;
        peer.send(Message::Text("change".into())).await?;
        assert_eq!(
            client.event("message", &generation).await?["data"],
            "change"
        );
    }
    peer.close(Some(CloseFrame {
        code: CloseCode::Away,
        reason: "finished".into(),
    }))
    .await?;
    let close = client.event("closed", &generation).await?;
    assert_eq!(close["code"], 1001);
    assert_eq!(close["reason"], "finished");
    Ok(())
}

#[tokio::test]
async fn silent_socket_expires_after_unanswered_ping() -> Result {
    let (_kernel, mut client) = setup().await?;
    let (mut peer, generation) = connect(&client).await?;
    client.event("open", &generation).await?;
    advance_seconds(26).await;
    assert!(matches!(
        timeout(WAIT, peer.next()).await?,
        Some(Ok(Message::Ping(_)))
    ));
    advance_seconds(16).await;
    assert_eq!(
        client.event("closed", &generation).await?["reason"],
        "timeout"
    );
    Ok(())
}

#[tokio::test]
async fn replacement_and_unwatch_are_scoped_by_owner_and_generation() -> Result {
    let (kernel, mut first) = setup().await?;
    let mut second = Client::attach(&kernel, "second").await?;
    let (_original, old) = connect(&first).await?;
    first.event("open", &old).await?;
    let (mut other, another) = connect(&second).await?;
    second.event("open", &another).await?;
    let (mut peer, new) = connect(&first).await?;
    assert!(new.as_u64() > old.as_u64());
    let events = [first.next().await?, first.next().await?];
    assert!(
        events.iter().any(|e| e["kind"] == "closed"
            && e["generation"] == old
            && e["reason"] == "superseded")
    );
    assert!(
        events
            .iter()
            .any(|e| e["kind"] == "open" && e["generation"] == new)
    );
    first
        .call("unwatch", json!({"key":"live","generation":old}))
        .await?;
    peer.send(Message::Text("alive".into())).await?;
    first.event("message", &new).await?;
    first
        .call("unwatch", json!({"key":"live","generation":new}))
        .await?;
    first.event("closed", &new).await?;
    other.send(Message::Text("alive".into())).await?;
    second.event("message", &another).await?;
    second.call("unwatch", json!({"key":"live"})).await?;
    second.event("closed", &another).await?;
    Ok(())
}

#[tokio::test]
async fn owner_unload_drops_only_owned_socket() -> Result {
    let (kernel, mut first) = setup().await?;
    let mut second = Client::attach(&kernel, "second").await?;
    let (mut peer, generation) = connect(&first).await?;
    first.event("open", &generation).await?;
    let (mut other, generation) = connect(&second).await?;
    second.event("open", &generation).await?;
    kernel.unload("first").await?;
    assert!(!matches!(timeout(WAIT, peer.next()).await?, Some(Ok(_))));
    other.send(Message::Text("alive".into())).await?;
    second.event("message", &generation).await?;
    kernel.unload("second").await?;
    Ok(())
}
