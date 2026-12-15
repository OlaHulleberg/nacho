use super::*;
use nacho_kernel::Kernel;
use tokio::net::TcpListener;
use tokio::time::timeout;

struct Candidate(String);

impl PluginInstance for Candidate {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "owner".into(),
            version: "1".into(),
            provides: vec![],
            requires: vec![services::HTTP.into()],
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let req = json!({"key":"socket","transport":"websocket","url":self.0});
            ctx.call_service(services::HTTP, "unwatch", Payload::json(&req)?)
                .await?;
            ctx.call_service(services::HTTP, "watch", Payload::json(&req)?)
                .await?;
            Ok(())
        })
    }
}

#[tokio::test]
async fn staged_mount_never_connects_until_commit() -> Result<(), Box<dyn std::error::Error>> {
    let kernel = Kernel::new();
    let http = Arc::new(LocalHttpPlugin::new());
    kernel
        .register_plugin(http.clone(), Payload::empty())
        .await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let candidate = || -> Arc<dyn PluginInstance> { Arc::new(Candidate(format!("ws://{addr}/"))) };
    kernel
        .register_plugin(candidate(), Payload::empty())
        .await?;
    let wait = Duration::from_secs(3);
    let (tcp, _) = timeout(wait, listener.accept()).await??;
    let mut peer = tokio_tungstenite::accept_async(tcp).await?;
    let id = ("owner".to_owned(), "socket".to_owned());
    let first = lock(&http.watches.active)[&id].generation;
    for commit in [false, true] {
        let stage = Arc::new(PluginStage::default());
        let publish_stage = stage.clone();
        let publish_http = http.clone();
        let owners = BTreeSet::from([id.0.clone()]);
        let result = kernel
            .replace_batch(
                vec![candidate()],
                stage.clone(),
                async {
                    assert_eq!(lock(&http.watches.active)[&id].generation, first);
                    assert!(lock(&stage.watches.0).contains_key(&id));
                    assert!(
                        timeout(Duration::from_millis(40), listener.accept())
                            .await
                            .is_err()
                    );
                    if !commit {
                        return Err(KernelError::plugin("rollback", "reject"));
                    }
                    Ok(())
                },
                move || {
                    publish_stage.watches.publish(&publish_http, &owners);
                    Ok(())
                },
            )
            .await;
        assert_eq!(result.is_ok(), commit);
        assert_eq!(lock(&http.watches.active)[&id].generation > first, commit);
    }
    let (tcp, _) = timeout(wait, listener.accept()).await??;
    let mut replacement = tokio_tungstenite::accept_async(tcp).await?;
    assert!(!matches!(timeout(wait, peer.next()).await?, Some(Ok(_))));
    http.unmount().await?;
    assert!(lock(&http.watches.active).is_empty());
    assert!(!matches!(
        timeout(wait, replacement.next()).await?,
        Some(Ok(_))
    ));
    Ok(())
}

#[test]
fn passive_parser_only_retains_the_unfinished_line() {
    let spec = StreamSpec {
        session_id: "s",
        protocol: "nacho-turn",
        extractor: None,
        replay: None,
        passive: true,
    };
    let mut tracker = StreamTracker::new();
    tracker.push_chunk(b":keepalive\n\ndata: {\"type\":\"", &spec);
    assert_eq!(tracker.raw_body, b"data: {\"type\":\"");
    tracker.push_chunk(b"done\"}\r\n\r\n", &spec);
    assert!(tracker.raw_body.is_empty());
    assert!(matches!(
        tracker.frames.as_slice(),
        [TurnFrame::Done { .. }]
    ));
}

#[test]
fn done_frame_parses_seq_and_has_children_fields() {
    let spec = StreamSpec {
        session_id: "s",
        protocol: "nacho-turn",
        extractor: None,
        replay: None,
        passive: true,
    };
    let mut tracker = StreamTracker::new();
    tracker.push_chunk(
        b"data: {\"type\":\"done\",\"seq\":12,\"has_children\":false}\n\n",
        &spec,
    );
    assert!(matches!(
        tracker.frames.as_slice(),
        [TurnFrame::Done {
            seq: Some(12),
            has_children: Some(false),
        }]
    ));
}
