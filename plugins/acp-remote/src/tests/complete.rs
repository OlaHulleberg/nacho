use super::*;

fn completion_input() -> Value {
    serde_json::json!({
        "config":{"provider":"acp:demo-cli","model":"quick","permission_mode":"full_access"},
        "messages":[{"role":"system","content":"Be concise"},{"role":"user","content":"Hello"}],
        "tools":[{"name":"ignored","description":"ignored","parameters":{}}],
        "stream_session_id":"ignored"
    })
}

#[test]
fn complete_uses_a_single_json_request_without_session_or_tool_state() {
    let host = setup_configured_host();
    let preset = host.preset.lock().unwrap().clone().unwrap();
    assert_eq!(preset.fast_models, sample_harness().fast_models);
    assert!(preset.fast_text_ready);
    let before = host.kv.lock().unwrap().clone();
    host.remote_calls.lock().unwrap().clear();
    host.emitted.lock().unwrap().clear();
    let result = block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "complete",
        completion_input(),
    ))
    .unwrap();
    assert_eq!(result["content"], "clean answer");
    assert_eq!(result["tool_calls"], serde_json::json!([]));
    let req = host.last_proxy_req.lock().unwrap().clone().unwrap();
    assert!(req.ephemeral && req.fresh && req.harness.disable_default_tools);
    assert_eq!(req.model.as_deref(), Some("quick"));
    assert_eq!(req.system_prompt.as_deref(), Some("Be concise"));
    assert_eq!(req.prompt, "Hello");
    assert!(req.session_id.is_empty());
    assert!(req.mcp.is_none() && req.external_session_id.is_none());
    assert_eq!(
        req.permission_mode,
        nacho_contracts::llm::PermissionMode::Supervised
    );
    assert_eq!(*host.kv.lock().unwrap(), before);
    assert!(host.emitted.lock().unwrap().is_empty());
    assert_eq!(*host.remote_calls.lock().unwrap(), ["request"]);
}

#[test]
fn fast_readiness_and_completion_only_peek_at_on_demand_hosts() {
    let host = setup_ephemeral_host();
    assert!(
        !host
            .preset
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .fast_text_ready
    );
    let complete = || {
        block_on(api::dispatch(
            &host,
            services::ACP_REMOTE,
            "complete",
            completion_input(),
        ))
    };
    assert_eq!(complete().unwrap_err().code, "acp_unavailable");
    assert!(host.last_proxy_req.lock().unwrap().is_none());
    *host.warm_endpoint.lock().unwrap() = Some(AcpHostEndpoint {
        host_id: "custom".into(),
        endpoint_url: sample_http_config().static_http.endpoint_url,
        headers: BTreeMap::new(),
        ephemeral: true,
    });
    let cfg = block_on(api::load_config(&host)).unwrap();
    block_on(api::sync_provider_preset(&host, &cfg));
    assert!(
        host.preset
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .fast_text_ready
    );
    assert_eq!(complete().unwrap()["content"], "clean answer");
    *host.warm_endpoint.lock().unwrap() = None;
    assert_eq!(complete().unwrap_err().code, "acp_unavailable");
    assert!(host.ensure_session_ids.lock().unwrap().is_empty());
}

#[test]
fn cloud_completion_requires_warm_projection_and_releases_its_grant() {
    use serde_json::json;
    let host = setup_configured_host();
    block_on(crate::store::put(&host, "runtimes", "default", &"pool")).unwrap();
    let complete = || {
        block_on(api::dispatch(
            &host,
            services::ACP_REMOTE,
            "complete",
            completion_input(),
        ))
    };
    assert_eq!(complete().unwrap_err().code, "acp_unavailable");
    *host.pool_projection.lock().unwrap() = json!({
        "active_host_id":"remote", "idle_timeout_secs":60, "fast_text_ready":true,
        "hosts":[{"id":"remote","label":"Active","service":"fixture","plugin_id":"test",
            "icon":"","description":"","readiness":"ready"}],
        "harnesses":[sample_harness()]
    });
    block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "list",
        Value::Null,
    ))
    .unwrap();
    let preset = host.preset.lock().unwrap().clone().unwrap();
    assert!(preset.fast_text_ready);
    assert_eq!(preset.fast_models, sample_harness().fast_models);
    host.remote_calls.lock().unwrap().clear();
    assert_eq!(complete().unwrap()["content"], "clean answer");
    assert_eq!(
        *host.remote_calls.lock().unwrap(),
        ["acp_grant", "request", "acp_release"]
    );
}

#[test]
fn desktop_cloud_completion_forwards_via_pool_operation_without_acp_grant() {
    use serde_json::json;
    let host = setup_configured_host();
    block_on(crate::store::put(
        &host,
        "runtimes",
        "default",
        &"remote-cloud",
    ))
    .unwrap();
    let complete = || {
        block_on(api::dispatch(
            &host,
            services::ACP_REMOTE,
            "complete",
            completion_input(),
        ))
    };
    host.remote_calls.lock().unwrap().clear();
    assert_eq!(complete().unwrap_err().code, "acp_unavailable");
    assert!(host.remote_calls.lock().unwrap().is_empty());
    *host.pool_projection.lock().unwrap() = json!({
        "active_host_id":"remote", "idle_timeout_secs":60, "fast_text_ready":true,
        "hosts":[{"id":"remote","label":"Active","service":"fixture","plugin_id":"test",
            "icon":"","description":"","readiness":"ready"}],
        "harnesses":[sample_harness()]
    });
    block_on(api::dispatch(
        &host,
        services::ACP_REMOTE,
        "list",
        Value::Null,
    ))
    .unwrap();
    *host.pool_raw_response.lock().unwrap() = Some(json!({
        "content": "Concise thread title",
        "tool_calls": [],
        "finish_reason": "stop"
    }));
    host.remote_calls.lock().unwrap().clear();
    host.pool_inputs.lock().unwrap().clear();
    let res = complete().unwrap();
    assert_eq!(res["content"], "Concise thread title");
    assert_eq!(*host.remote_calls.lock().unwrap(), ["pool_operation"]);
    let forwarded = host.pool_inputs.lock().unwrap();
    assert_eq!(forwarded.len(), 1);
    assert_eq!(forwarded[0]["service"], services::ACP_REMOTE);
    assert_eq!(forwarded[0]["method"], "complete");
    assert_eq!(forwarded[0]["include_acp_projection"], false);
    assert_eq!(forwarded[0]["input"], completion_input());
}

#[test]
fn complete_error_redacts_proxy_endpoint_and_bearer_secret() {
    let endpoint_url = sample_http_config().static_http.endpoint_url;
    let mut headers = BTreeMap::new();
    headers.insert(
        "authorization".into(),
        "Bearer super-secret-proxy-token".into(),
    );
    let endpoint = AcpHostEndpoint {
        host_id: "custom".into(),
        endpoint_url: endpoint_url.clone(),
        headers,
        ephemeral: true,
    };
    let leaked = HostError::new(
        "http",
        format!("POST {endpoint_url}/v1/complete failed with super-secret-proxy-token"),
    );
    let redacted = crate::grant::redact(&endpoint, leaked);
    assert!(!redacted.message.contains(&endpoint_url));
    assert!(!redacted.message.contains("super-secret-proxy-token"));
}

#[test]
fn signed_out_or_disabled_harness_is_never_eligible() {
    let host = setup_configured_host();
    let mut harness = sample_harness();
    harness.auth = Some(Default::default());
    for enabled in [true, false] {
        harness.enabled = enabled;
        block_on(api::dispatch(
            &host,
            services::ACP_REMOTE,
            "register_harness",
            serde_json::json!({"harness":harness}),
        ))
        .unwrap();
        assert!(
            !host
                .preset
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .fast_text_ready
        );
        assert!(
            block_on(api::dispatch(
                &host,
                services::ACP_REMOTE,
                "complete",
                completion_input()
            ))
            .is_err()
        );
        assert!(host.last_proxy_req.lock().unwrap().is_none());
        harness.auth = None;
    }
}
