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

async fn race(kernel: &Kernel) -> Result<AcpHostEndpoint, Box<dyn Error>> {
    let (a, b, maintenance) = tokio::try_join!(
        ensure(kernel, "session-a"),
        ensure(kernel, "session-b"),
        ensure(kernel, "")
    )?;
    assert_eq!(a.endpoint_url, b.endpoint_url);
    assert_eq!(a.endpoint_url, maintenance.endpoint_url);
    assert_eq!(a.headers, b.headers);
    assert_eq!(a.headers, maintenance.headers);
    Ok(a)
}

#[tokio::test]
async fn sessions_and_maintenance_share_one_owned_vm_across_sleep() -> Result<(), Box<dyn Error>> {
    let (kernel, server) = fixture().await?;
    let first = race(&kernel).await?;
    let _: Value = call_json(&kernel, ACP_BOAT_SERVICE, "sleep", &Value::Null).await?;
    assert_eq!(race(&kernel).await?.endpoint_url, first.endpoint_url);
    assert_eq!(server.lock_sandboxes().len(), 1);
    let tel = server.lock_telemetry();
    assert_eq!(tel.create_bodies.len(), 1);
    assert_eq!(tel.org_headers, ["org-a"]);
    assert_eq!(tel.create_keys.len(), 1);
    assert!(!tel.create_keys[0].is_empty());
    assert!(tel.resume_calls > 0);
    let labels = &tel.create_bodies[0]["labels"];
    assert_eq!(labels["nacho_org"], "org-a");
    assert_eq!(labels["nacho_deployment"], "deploy-a");
    assert_eq!(labels["nacho_generation"], "7");
    assert_eq!(labels["nacho_role"], "acp-proxy");
    assert!(labels["nacho_claim"].is_string());
    Ok(())
}

#[tokio::test]
async fn lost_create_and_transient_404_reconcile_all_pages() -> Result<(), Box<dyn Error>> {
    let (kernel, server) = fixture().await?;
    server.seed_ready_sandbox("aa_foreign", "small", 60000);
    server.lock_telemetry().lose_create = true;
    assert!(ensure(&kernel, "s1").await.is_err());
    server.lock_telemetry().fail_list_at = Some(1);
    assert!(ensure(&kernel, "s2").await.is_err());
    server.lock_telemetry().fail_list_at = None;
    let endpoint = ensure(&kernel, "s3").await?;
    assert!(endpoint.endpoint_url.ends_with("/bx_e2e_1"));
    server.lock_telemetry().next_get_status = Some(StatusCode::NOT_FOUND);
    assert_eq!(
        ensure(&kernel, "").await?.endpoint_url,
        endpoint.endpoint_url
    );
    let tel = server.lock_telemetry();
    assert_eq!(tel.list_offsets, [0, 0, 1, 0, 1, 0, 1]);
    assert_eq!(tel.create_bodies.len(), 1);
    Ok(())
}

#[tokio::test]
async fn failed_list_blocks_create_and_ambiguous_match_blocks_adoption()
-> Result<(), Box<dyn Error>> {
    let (kernel, server) = fixture().await?;
    server.lock_telemetry().fail_list_at = Some(0);
    assert!(ensure(&kernel, "s1").await.is_err());
    assert!(server.lock_telemetry().create_bodies.is_empty());
    server.lock_telemetry().fail_list_at = None;
    server.lock_telemetry().lose_create = true;
    assert!(ensure(&kernel, "s2").await.is_err());
    {
        let mut map = server.lock_sandboxes();
        let mut duplicate = map["bx_e2e_1"].clone();
        duplicate.id = "zz_duplicate".into();
        map.insert(duplicate.id.clone(), duplicate);
    }
    let error = ensure(&kernel, "s3")
        .await
        .err()
        .ok_or("expected ambiguous match")?;
    assert!(error.to_string().contains("Multiple Boat VMs"));
    let tel = server.lock_telemetry();
    assert!(tel.commands_seen.is_empty());
    assert_eq!(tel.create_bodies.len(), 1);
    Ok(())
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

#[tokio::test]
async fn uncertain_create_survives_restart_and_empty_list() -> Result<(), Box<dyn Error>> {
    let server = fast_server().await?;
    let dir = std::env::temp_dir().join(format!("nacho-boat-{}", getrandom::u64()?));
    std::fs::create_dir(&dir)?;
    let db = dir.join("state.sqlite");
    {
        let kernel = release::boot(&server, Some(&db)).await?;
        kv_put(
            &kernel,
            "acp_host_boat",
            "config",
            json!({
                "api_key":"boat_e2e_key","api_base":format!("http://{}",server.addr)
            }),
        )
        .await?;
        server.lock_telemetry().lose_create = true;
        assert!(ensure(&kernel, "s1").await.is_err());
    }
    let hidden = server
        .lock_sandboxes()
        .remove("bx_e2e_1")
        .ok_or("missing VM")?;
    {
        let kernel = release::boot(&server, Some(&db)).await?;
        assert!(ensure(&kernel, "s2").await.is_err());
        server.lock_sandboxes().insert(hidden.id.clone(), hidden);
        let recovered = ensure(&kernel, "s3").await?;
        assert!(recovered.endpoint_url.ends_with("/bx_e2e_1"));
        assert_eq!(server.lock_telemetry().create_bodies.len(), 1);
    }
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn workspace_recovers_lost_create_and_rejects_foreign_binding() -> Result<(), Box<dyn Error>>
{
    let server = fast_server().await?;
    let (kernel, _) = boot_full_kernel(None).await?;
    kv_put(
        &kernel,
        "sandbox_boat",
        "config",
        json!({
            "api_key":"boat_e2e_key","api_base":format!("http://{}",server.addr)
        }),
    )
    .await?;
    let req = build_long_exec_req("workspace");
    let exec = || call_json::<_, SandboxExecRes>(&kernel, SANDBOX_BOAT_SERVICE, "exec", &req);
    server.lock_telemetry().lose_create = true;
    assert!(exec().await.is_err());
    assert_eq!(exec().await?.result.exit_code, 0);
    {
        let mut map = server.lock_sandboxes();
        let sb = map.get_mut("bx_e2e_1").ok_or("missing VM")?;
        assert_eq!(sb.labels["nacho_role"], "workspace");
        sb.labels["nacho_session"] = json!("another-workspace");
    }
    let count = server.lock_telemetry().commands_seen.len();
    assert!(exec().await.is_err());
    let tel = server.lock_telemetry();
    assert_eq!(tel.commands_seen.len(), count);
    assert_eq!(tel.create_bodies.len(), 1);
    Ok(())
}

#[tokio::test]
async fn clients_remain_usable_when_the_other_plugin_is_disabled() -> Result<(), Box<dyn Error>> {
    for disabled in ["nacho.sandbox-boat", "nacho.acp-host-boat"] {
        let server = fast_server().await?;
        let kernel = release::boot(&server, None).await?;
        kv_put(
            &kernel,
            "sandbox_boat",
            "config",
            json!({
                "api_key":"boat_e2e_key","api_base":format!("http://{}",server.addr)
            }),
        )
        .await?;
        let _: Value = call_json(
            &kernel,
            services::KERNEL_CONTROL,
            "disable_plugin",
            &json!({"plugin_id":disabled}),
        )
        .await?;
        if disabled == "nacho.sandbox-boat" {
            ensure(&kernel, "s1").await?;
        } else {
            let _: SandboxExecRes = call_json(
                &kernel,
                SANDBOX_BOAT_SERVICE,
                "exec",
                &build_long_exec_req("workspace"),
            )
            .await?;
        }
        assert_eq!(server.lock_sandboxes().len(), 1);
    }
    Ok(())
}

async fn legacy_fixture(labels: Value) -> Result<(Kernel, Arc<MockBoatState>), Box<dyn Error>> {
    let server = fast_server().await?;
    let kernel = release::boot(&server, None).await?;
    let id = "sbx-legacy-1";
    server.seed_ready_sandbox(id, "small", 60000);
    server
        .lock_sandboxes()
        .get_mut(id)
        .ok_or("missing VM")?
        .labels = labels;
    kv_put(
        &kernel,
        "acp_host_boat",
        "config",
        json!({
            "api_key":"fixture-key","api_base":format!("http://{}",server.addr),
            "deployment_id":"deploy-a","ready_poll_interval_ms":10
        }),
    )
    .await?;
    kv_put(
        &kernel,
        "acp_host_boat",
        "vm_state",
        json!({"sandbox_id":id}),
    )
    .await?;
    Ok((kernel, server))
}

#[tokio::test]
async fn bound_legacy_acp_survives_supported_and_rejected_label_patches()
-> Result<(), Box<dyn Error>> {
    for supported in [true, false] {
        let legacy = json!({"nacho_managed":"true","nacho_acp_proxy":"true","extra":"keep"});
        let (kernel, server) = legacy_fixture(legacy.clone()).await?;
        server.lock_telemetry().label_patch_status =
            (!supported).then_some(StatusCode::BAD_REQUEST);
        let endpoint = ensure(&kernel, "first").await?;
        assert!(endpoint.endpoint_url.ends_with("/sbx-legacy-1"));
        assert_eq!(
            ensure(&kernel, "second").await?.endpoint_url,
            endpoint.endpoint_url
        );
        let _: Value = call_json(&kernel, ACP_BOAT_SERVICE, "sleep", &Value::Null).await?;
        ensure(&kernel, "wake").await?;
        let labels = server.lock_sandboxes()["sbx-legacy-1"].labels.clone();
        let tel = server.lock_telemetry();
        let patch = tel
            .patch_bodies
            .iter()
            .find(|(_, body)| body["labels"].is_object())
            .ok_or("missing label patch")?;
        assert_eq!(patch.0, "sbx-legacy-1");
        assert_eq!(patch.1["labels"]["extra"], "keep");
        assert_eq!(patch.1["labels"]["nacho_deployment"], "deploy-a");
        assert_eq!(patch.1["labels"]["nacho_role"], "acp-proxy");
        assert!(patch.1["labels"]["nacho_claim"].is_string());
        assert_eq!(
            labels,
            if supported {
                patch.1["labels"].clone()
            } else {
                legacy
            }
        );
        assert!(tel.create_bodies.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn legacy_binding_refuses_unmanaged_and_foreign_vms_without_mutating_them()
-> Result<(), Box<dyn Error>> {
    for labels in [
        json!({"nacho_managed":"true","nacho_acp_proxy":"true","nacho_deployment":"other"}),
        json!({"nacho_acp_proxy":"true"}),
        json!({"nacho_managed":"true"}),
    ] {
        let (kernel, server) = legacy_fixture(labels).await?;
        let err = ensure(&kernel, "session")
            .await
            .err()
            .ok_or("unexpected adoption")?;
        assert!(err.to_string().contains("boat_ownership"), "{err}");
        let tel = server.lock_telemetry();
        assert!(tel.patch_bodies.is_empty());
        assert!(tel.create_bodies.is_empty());
        assert!(tel.commands_seen.is_empty());
    }
    Ok(())
}
