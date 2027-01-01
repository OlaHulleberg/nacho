use super::*;
use futures_util::SinkExt;
use nacho_kernel::Kernel;
use tokio::net::TcpListener;

struct Observer(mpsc::UnboundedSender<Value>);

impl PluginInstance for Observer {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "observer".into(),
            version: "1".into(),
            requires: vec![],
            provides: vec![],
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.subscribe(format!("{}observer", topics::HTTP_WATCH_PREFIX))?;
            Ok(())
        })
    }

    fn on_event<'a>(&'a self, _: &'a str, data: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let event: Value = data.parse_json()?;
            if event["kind"] == "message" {
                let _ = self.0.send(event);
            }
            Ok(())
        })
    }
}

async fn echo(listener: TcpListener) -> Result<(), KernelError> {
    let (stream, _) = listener.accept().await.map_err(header_err)?;
    let mut socket = tokio_tungstenite::accept_async(stream)
        .await
        .map_err(header_err)?;
    for expected in [Message::text("héllo"), Message::binary(vec![0, 255])] {
        let actual = socket.next().await.transpose().map_err(header_err)?;
        assert_eq!(actual.as_ref(), Some(&expected));
        socket.send(expected).await.map_err(header_err)?;
    }
    Ok(())
}

async fn send(kernel: &Kernel, owner: &str, request: Value) -> Result<(), KernelError> {
    let caller = Caller::Plugin(owner.into());
    let result = kernel
        .forward_service(
            &caller,
            services::HTTP,
            "watch_send",
            Payload::json(&request)?,
        )
        .await?;
    assert!(result.parse_json::<HttpWatchSendRes>()?.sent);
    Ok(())
}

#[tokio::test]
async fn websocket_watch_send() -> Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("ws:{}{}", "/".repeat(2), listener.local_addr()?);
    let server = tokio::spawn(echo(listener));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let kernel = Kernel::new();
    kernel
        .register_plugin(Arc::new(LocalHttpPlugin::new()), Payload::empty())
        .await?;
    kernel
        .register_plugin(Arc::new(Observer(tx)), Payload::empty())
        .await?;
    let caller = Caller::Plugin("observer".into());
    let req = Payload::json(&json!({"key":"socket","transport":"websocket","url":url}))?;
    let res = kernel
        .forward_service(&caller, services::HTTP, "watch", req)
        .await?;
    let generation = res.parse_json::<HttpWatchRes>()?.generation;
    let text = json!({"key":"socket","generation":generation,"data":"héllo","owner":"observer"});
    assert!(send(&kernel, "other", text.clone()).await.is_err());
    let stale = json!({"key":"socket","generation":generation+1,"data":"bad"});
    assert!(send(&kernel, "observer", stale).await.is_err());
    send(&kernel, "observer", text).await?;
    send(
        &kernel,
        "observer",
        json!({"key":"socket","data":"AP8=","encoding":"base64"}),
    )
    .await?;
    let timeout = Duration::from_secs(10);
    tokio::time::timeout(timeout, server).await???;
    let first = tokio::time::timeout(timeout, rx.recv())
        .await?
        .ok_or("No text")?;
    let second = tokio::time::timeout(timeout, rx.recv())
        .await?
        .ok_or("No binary")?;
    assert_eq!(first["data"], "héllo");
    assert_eq!(second["data"], "AP8=");
    assert_eq!(second["encoding"], "base64");
    assert_eq!(second["generation"], generation);
    Ok(())
}
