use super::{FakeHost, block_on, sample_turn, setup_ephemeral_host};
use crate::{api, grant, operation};
use nacho_contracts::services;
use serde_json::{Value, json};

fn pool_host() -> FakeHost {
    let host = setup_ephemeral_host();
    host.kv
        .lock()
        .unwrap()
        .insert(("runtimes".into(), "default".into()), json!("pool"));
    host
}

async fn steer(host: &FakeHost) -> Value {
    let req = sample_turn();
    api::dispatch(
        host,
        services::ACP_REMOTE,
        "steer_external_turn",
        json!({"session_id":req.session_id,"turn_id":req.turn_id,
            "id":"nudge","prompt":"change direction","images":[]}),
    )
    .await
    .unwrap()
}

#[test]
fn steering_borrows_the_turn_route_until_finish() {
    let host = pool_host();
    block_on(async {
        let req = sample_turn();
        let sid = &req.session_id;
        let grant = grant::acquire(&host, sid, Some("demo-cli")).await.unwrap();
        let (receipt, _) = operation::claim(&host, &req, &grant, None).await.unwrap();
        let stored = serde_json::to_string(&receipt).unwrap();
        assert!(!stored.contains("proxy-secret"));
        assert!(!stored.contains("acp.example.com"));
        host.remote_calls.lock().unwrap().clear();
        assert_eq!(steer(&host).await["accepted"], true);
        assert_eq!(*host.remote_calls.lock().unwrap(), ["request"]);
        assert_eq!(
            host.last_control.lock().unwrap().as_ref().unwrap().url,
            "https://acp.example.com/v1/sessions/sess-42/steer"
        );
        receipt.finish(&host, sid, true).await;
        assert_eq!(steer(&host).await["accepted"], false);
        let kv = host.kv.lock().unwrap();
        assert!(
            kv[&("acp_remote".into(), format!("operation:{sid}"))]
                .get("route")
                .is_none()
        );
    });
}

#[test]
fn missing_expired_or_unauthorized_routes_borrow_and_release_one_grant() {
    for reason in ["missing", "expired", "unauthorized"] {
        let host = pool_host();
        block_on(async {
            let req = sample_turn();
            let sid = &req.session_id;
            let mut grant = grant::acquire(&host, sid, Some("demo-cli")).await.unwrap();
            if reason == "expired" {
                grant.expires_at_ms = Some(0);
            }
            if reason == "unauthorized" {
                grant.endpoint.endpoint_url = "https://expired.example.com".into();
            }
            let _receipt = operation::claim(&host, &req, &grant, None).await.unwrap();
            if reason == "missing" {
                let mut kv = host.kv.lock().unwrap();
                let key = ("acp_remote".into(), format!("operation:{sid}"));
                kv.get_mut(&key)
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .remove("route");
            }
            host.remote_calls.lock().unwrap().clear();
            assert_eq!(steer(&host).await["accepted"], true);
            let mut calls = vec!["acp_grant", "request", "acp_release"];
            if reason == "unauthorized" {
                calls.insert(0, "request");
            }
            assert_eq!(*host.remote_calls.lock().unwrap(), calls);
        });
    }
}

#[cfg(feature = "native")]
mod cancel {
    use super::*;
    use crate::host::Host;
    use nacho_contracts::topics::AGENT_CANCEL_REQUESTED;
    use nacho_kernel::{
        BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance,
    };
    use std::sync::Arc;

    impl PluginInstance for FakeHost {
        fn describe(&self) -> Manifest {
            Manifest {
                id: "test.host".into(),
                version: "1".into(),
                provides: [services::STORAGE, services::HTTP]
                    .map(str::to_owned)
                    .to_vec(),
                requires: vec![],
            }
        }

        fn mount(&self, ctx: Context, _: Payload) -> BoxFuture<'_, Result<(), KernelError>> {
            Box::pin(async move {
                ctx.provide_service(services::STORAGE)?;
                ctx.provide_service(services::HTTP)?;
                Ok(())
            })
        }

        fn invoke_service<'a>(
            &'a self,
            service: &'a str,
            method: &'a str,
            input: Payload,
        ) -> BoxFuture<'a, Result<Payload, KernelError>> {
            Box::pin(async move {
                let result = self
                    .call(service, method, input.parse_json()?)
                    .await
                    .unwrap();
                Payload::json(&result)
            })
        }
    }

    #[test]
    fn cancel_returns_before_http_and_posts_with_a_short_deadline() {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async {
                let kernel = Kernel::new();
                let host = Arc::new(pool_host());
                let req = sample_turn();
                let sid = &req.session_id;
                let grant = grant::acquire(&*host, sid, Some("demo-cli")).await.unwrap();
                let _receipt = operation::claim(&*host, &req, &grant, None).await.unwrap();
                kernel
                    .register_plugin(host.clone(), Payload::empty())
                    .await
                    .unwrap();
                let plugin = Arc::new(crate::AcpRemoteNativePlugin::new());
                kernel
                    .register_plugin(plugin, Payload::empty())
                    .await
                    .unwrap();
                let payload =
                    Payload::json(&json!({"session_id":sid,"turn_id":req.turn_id})).unwrap();
                kernel.emit(AGENT_CANCEL_REQUESTED, payload).await.unwrap();
                assert!(host.last_control.lock().unwrap().is_none());
                tokio::time::timeout(std::time::Duration::from_secs(1), async {
                    while host.last_control.lock().unwrap().is_none() {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap();
                let control = host.last_control.lock().unwrap();
                let post = control.as_ref().unwrap();
                assert!(post.url.ends_with("/sess-42/cancel"));
                assert_eq!(post.headers["x-nacho-turn-id"], "3");
                assert_eq!(post.timeout_ms, Some(3_000));
            });
    }
}
