use super::*;

pub(super) async fn fast_server() -> Result<Arc<MockBoatState>, Box<dyn Error>> {
    start_mock_boat_server(MockBoatConfig {
        ready_polls: 0,
        max_grant_ms: None,
        long_cmd_delay_ms: 0,
        ..MockBoatConfig::default()
    })
    .await
}

async fn fixture() -> Result<(Kernel, Arc<MockBoatState>), Box<dyn Error>> {
    let server = fast_server().await?;
    let kernel = release::boot(&server, None).await?;
    kv_put(
        &kernel,
        "acp_host_boat",
        "config",
        json!({
            "api_key":"boat_e2e_key","api_base":format!("http://{}",server.addr),
            "org":"org-a","deployment_id":"deploy-a","generation":7,"ready_poll_interval_ms":10
        }),
    )
    .await?;
    Ok((kernel, server))
}

pub(super) async fn ensure(kernel: &Kernel, id: &str) -> Result<AcpHostEndpoint, Box<dyn Error>> {
    call_json(
        kernel,
        ACP_BOAT_SERVICE,
        "ensure_endpoint",
        &EnsureAcpEndpointReq {
            session_id: id.into(),
            idle_timeout_secs: 60,
            force_refresh: id.is_empty(),
        },
    )
    .await
}

#[tokio::test]
async fn foreign_scopes_and_changed_cached_labels_cannot_be_used() -> Result<(), Box<dyn Error>> {
    let (kernel, server) = fixture().await?;
    server.lock_telemetry().lose_create = true;
    assert!(ensure(&kernel, "s1").await.is_err());
    {
        let mut map = server.lock_sandboxes();
        for key in [
            "nacho_org",
            "nacho_deployment",
            "nacho_role",
            "nacho_generation",
            "nacho_claim",
        ] {
            let mut foreign = map["bx_e2e_1"].clone();
            foreign.id = format!("aa_{key}");
            foreign.labels[key] = json!("foreign");
            map.insert(foreign.id.clone(), foreign);
        }
    }
    let endpoint = ensure(&kernel, "s2").await?;
    assert!(endpoint.endpoint_url.ends_with("/bx_e2e_1"));
    let count = server.lock_telemetry().commands_seen.len();
    super::patch_acp_vm_state(&kernel, "verified_at_ms", json!(1)).await?;
    server
        .lock_sandboxes()
        .get_mut("bx_e2e_1")
        .ok_or("missing vm")?
        .labels["nacho_org"] = json!("org-b");
    assert!(ensure(&kernel, "s3").await.is_err());
    assert!(ensure(&kernel, "").await.is_err());
    let peek: Value = call_json(&kernel, ACP_BOAT_SERVICE, "peek_endpoint", &Value::Null).await?;
    assert!(peek.is_null());
    let tel = server.lock_telemetry();
    assert_eq!(tel.commands_seen.len(), count);
    assert_eq!(tel.create_bodies.len(), 1);
    Ok(())
}
