use super::*;

type Calls = Arc<Mutex<Vec<Value>>>;

async fn manage(
    State(calls): State<Calls>,
    headers: HeaderMap,
    Json(input): Json<Value>,
) -> (StatusCode, Json<Value>) {
    assert_eq!(headers["authorization"], "Bearer ndev_test");
    if input["require_enrollment"] == true {
        assert_eq!(input["service"], services::SANDBOXES);
        assert_eq!(input["method"], "list");
        assert_eq!(input["input"], json!({}));
        return (StatusCode::OK, Json(json!({"providers":[]})));
    }
    let fail = input["method"] == "check_health";
    let refresh = input["include_acp_projection"] == true;
    let list = input["method"] == "list" && input["input"]["include_catalogs"] == true;
    calls
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .push(input);
    if fail {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":"pool offline"})),
        )
    } else if refresh {
        (StatusCode::OK, Json(json!({
            "result":{"ok":true,"data":null},
            "acp_projection":{"active_host_id":"boat","idle_timeout_secs":120}
        })))
    } else if list {
        (
            StatusCode::OK,
            Json(json!({
                "active_host_id":"boat", "idle_timeout_secs":120,
                "hosts":[{"id":"boat","plugin_id":"test","service":"fixture","label":"Boat",
                    "icon":"","description":"","readiness":"ready"}],
                "harnesses":[{"id":"codex","label":"Codex","command":"codex"}],
                "catalogs":{"codex":{"models":[{"id":"cloud-model","label":"Pool discovery"}]}}
            })),
        )
    } else {
        (StatusCode::OK, Json(json!({"ok":true,"data":null})))
    }
}

async fn configure(kernel: &Kernel, calls: Calls) -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let router = Router::new()
        .route("/pool/manage", post(manage))
        .route("/health",get(||async{
            Json(json!({"ok":true,"worker_api":6,"capabilities":["pool_revisions_v1","boat_inventory_v1"]}))
        }))
        .route(
            "/pool/projection",
            get(|| async { Json(json!({"revision":8})) }),
        )
        .with_state(calls);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    kv_put(kernel, "runtimes", "separate_local_acp", json!(true)).await?;
    kv_put(kernel,"runtime_cf","config",json!({
        "account":"fixture","worker_url":url,"device_id":"dev_test","api_token":"ndev_test","worker_api":6,
        "observed":{"capabilities":["pool_revisions_v1"],"observed_at_ms":1,"highest_sequence":0,"worker_api":6}
    })).await?;
    for method in ["disable_plugin", "enable_plugin"] {
        let _: Value = call_json(
            kernel,
            services::KERNEL_CONTROL,
            method,
            &json!({"plugin_id":"nacho.runtime.cloudflare"}),
        )
        .await?;
    }
    let keys: Value = call_json(
        kernel,
        services::STORAGE,
        "kv_list",
        &json!({"namespace":"runtime_cf"}),
    )
    .await?;
    for entry in keys["entries"].as_array().ok_or("missing runtime keys")? {
        let key = entry["key"].as_str().ok_or("missing key")?;
        assert!(
            !["acp_pool_sync_fp:", "pool_sync_fp:", "sync_fp:", "synced:"]
                .iter()
                .any(|prefix| key.starts_with(prefix))
        );
    }
    kernel.drain_events().await;
    kv_put(kernel, "runtimes", "default", json!("cloudflare")).await
}

async fn check_pool_catalog(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let _: Value = call_json(kernel, services::ACP_REMOTE, "list", &json!({})).await?;
    let preset: Value = call_json(
        kernel,
        services::STORAGE,
        "kv_get",
        &json!({"namespace":"providers_reg","key":"acp_codex"}),
    )
    .await?;
    assert_eq!(preset["value"]["models"], json!(["cloud-model"]));
    for (service, method) in [
        (services::ACP_REMOTE, "export_sync"),
        (services::ACP_REMOTE, "import_sync"),
        ("service.acp_host.boat", "export_config"),
        ("service.acp_host.boat", "import_config"),
        (services::SANDBOXES, "import_sync"),
    ] {
        assert!(
            kernel
                .call_service(service, method, Payload::empty())
                .await
                .is_err()
        );
    }
    Ok(())
}

async fn check_management(kernel: &Kernel, calls: &Calls) -> Result<(), Box<dyn Error>> {
    for method in [
        "start_auth",
        "check_versions",
        "update_harness",
        "list_models",
        "set_host_enabled",
    ] {
        let _: Value = call_json(
            kernel,
            services::ACP_REMOTE,
            method,
            &json!({"host_id":"boat","enabled":true,"harness_id":"codex"}),
        )
        .await?;
    }
    kernel.drain_events().await;
    check_pool_catalog(kernel).await?;
    for slot in ["settings:acp-agents", "sidebar_footer", "sidebar_footer_compact"] {
        let surface: Value = call_json(kernel, "service.ui.acp_remote", "render_ui", &json!({"slot":slot})).await?;
        if slot == "settings:acp-agents" {
            assert!(surface.to_string().contains("Codex"));
        }
    }
    let error = kernel
        .call_service(services::ACP_REMOTE, "check_health", Payload::empty())
        .await
        .err()
        .ok_or("expected pool error")?;
    assert!(
        error.to_string().contains("Cloud pool operation failed"),
        "{error}"
    );
    {
        let seen = calls.lock().unwrap_or_else(|err| err.into_inner());
        assert_eq!(seen.len(), 7);
        assert_eq!(seen[4]["expected_revision"], 8);
        assert!(seen[4]["operation_id"].is_string());
        assert!(!json!(*seen).to_string().contains("boat_e2e_key"));
    }
    Ok(())
}

#[tokio::test]
async fn settings_use_cloud_pool_even_with_working_local_credentials() -> Result<(), Box<dyn Error>>
{
    let server = claims::fast_server().await?;
    let kernel = release::boot(&server, None).await?;
    kv_put(&kernel,"acp_host_boat","config",json!({
        "api_key":"boat_e2e_key","api_base":format!("http://{}",server.addr),"ready_poll_interval_ms":10
    })).await?;
    kv_put(
        &kernel,
        "acp_host_boat",
        "vm_state",
        json!({"sandbox_id":"previously-shared"}),
    )
    .await?;
    let calls = Calls::default();
    configure(&kernel, calls.clone()).await?;
    check_management(&kernel, &calls).await?;
    let _: Value = call_json(
        &kernel,
        services::KERNEL_CONTROL,
        "disable_plugin",
        &json!({"plugin_id":"nacho.runtime.cloudflare"}),
    )
    .await?;
    assert!(claims::ensure(&kernel, "unreachable").await.is_err());
    assert!(server.lock_telemetry().create_bodies.is_empty());
    kv_put(&kernel, "runtimes", "default", json!("local")).await?;
    claims::ensure(&kernel, "local").await?;
    let tel = server.lock_telemetry();
    assert_eq!(tel.create_bodies.len(), 1);
    let deployment = tel.create_bodies[0]["labels"]["nacho_deployment"]
        .as_str()
        .ok_or("deployment missing")?;
    assert!(deployment.starts_with("local-"));
    Ok(())
}

#[tokio::test]
async fn cloud_inventory_and_gc_never_fall_back_to_local_boat() -> Result<(), Box<dyn Error>> {
    let server = claims::fast_server().await?;
    let (kernel, _) = boot_full_kernel(None).await?;
    kv_put(
        &kernel,
        "sandbox_boat",
        "config",
        json!({
            "api_key":"local","api_base":format!("http://{}",server.addr)
        }),
    )
    .await?;
    let calls = Calls::default();
    configure(&kernel, calls.clone()).await?;
    for method in ["inventory", "lifecycle_gc"] {
        let _: Value = call_json(
            &kernel,
            SANDBOX_BOAT_SERVICE,
            method,
            &json!({"enabled":true}),
        )
        .await?;
    }
    let seen = calls.lock().unwrap_or_else(|err| err.into_inner());
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0]["method"], "inventory");
    assert!(seen[0]["input"].is_null());
    assert_eq!(seen[1]["method"], "lifecycle_gc");
    assert_eq!(seen[1]["expected_revision"], 8);
    assert_eq!(seen[1]["input"]["enabled"], true);
    assert!(server.lock_telemetry().list_offsets.is_empty());
    Ok(())
}
