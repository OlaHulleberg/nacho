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

#[test]
fn pause_session_uses_active_turn_and_falls_back_to_scoped_cancel() {
    for version in [20, 21, 22] {
        let host = pool_host();
        block_on(async {
            let req = sample_turn();
            let sid = &req.session_id;
            let grant = grant::acquire(&host, sid, Some("demo-cli")).await.unwrap();
            let _owner = operation::claim(&host, &req, &grant, None).await.unwrap();
            *host.proxy_api.lock().unwrap() = Some(version);
            let result = api::dispatch(
                &host,
                services::ACP_REMOTE,
                "pause_session",
                json!({"session_id":sid,"grace_ms":720,"force":true}),
            )
            .await
            .unwrap();
            let control = host.last_control.lock().unwrap().clone().unwrap();
            assert_eq!(control.method, "POST");
            if version < 21 {
                assert!(control.url.ends_with("/sess-42/cancel"));
                assert_eq!(control.headers["x-nacho-turn-id"], "3");
                assert_eq!(result["cancelled"], true);
            } else {
                assert!(control.url.ends_with("/sess-42/pause"));
                let body: Value = serde_json::from_str(&control.body.unwrap()).unwrap();
                assert_eq!(body, json!({"turn_id":3,"grace_ms":720,"force":true}));
                assert_eq!(result["paused"], true);
            }
        });
    }
}

#[test]
fn paused_receipt_resumes_stored_session_without_attaching() {
    let host = pool_host();
    let mut req = sample_turn();
    let key = ("acp_remote".into(), format!("operation:{}", req.session_id));
    *host.stream_response.lock().unwrap() = Some(nacho_contracts::http::HttpResponse {
        status: 200,
        headers: Default::default(),
        body: format!(
            "data: {}\n\n",
            json!({"type":"error","stop_reason":"paused_for_update","retryable":true,"message":"Paused for runtime update","external_session_id":"saved-session"})
        ),
    });
    let paused = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "run_external_turn",
        json!(req),
    ))
    .unwrap();
    assert_eq!(paused["stop"]["reason"], "paused_for_update");
    assert_eq!(paused["stop"]["retryable"], true);
    assert_eq!(paused["stop"]["detail"], "Paused for runtime update");
    let receipt = host.kv.lock().unwrap()[&key].clone();
    assert_eq!(receipt["phase"], "paused_for_update");
    assert_released(&host, &receipt);
    *host.stream_response.lock().unwrap() = None;
    req.fresh = false;
    req.prompt = "Continue directly".into();
    block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "resume_external_turn",
        json!(req),
    ))
    .unwrap();
    assert!(
        !host
            .http_requests
            .lock()
            .unwrap()
            .iter()
            .any(|(url, _)| url.contains("/v1/operations/"))
    );
    let next = host.last_proxy_req.lock().unwrap().clone().unwrap();
    assert_eq!(next.external_session_id.as_deref(), Some("saved-session"));
    assert!(next.mcp.is_some());
    let after = host.kv.lock().unwrap()[&key].clone();
    assert_ne!(after["operation_id"], receipt["operation_id"]);
    assert_eq!(after["phase"], "completed");
}

fn assert_released(host: &FakeHost, receipt: &Value) {
    assert!(receipt["lease"].is_null());
    assert!(
        host.kv
            .lock()
            .unwrap()
            .keys()
            .all(|(_, k)| !k.starts_with("nmcp_"))
    );
    assert!(
        host.remote_calls
            .lock()
            .unwrap()
            .iter()
            .any(|m| m == "acp_release")
    );
}
