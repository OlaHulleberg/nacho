use super::*;

type Server = Arc<MockBoatState>;
type ResultBox<T> = Result<T, Box<dyn Error>>;

pub(super) fn routes() -> Router<Server> {
    Router::new()
        .route("/proxy/{id}/v1/auth/start", post(signed_in))
        .route("/sandboxes/{id}/snapshots", post(old_save))
        .route("/snapshots", get(snapshots))
        .route("/saved-snapshots", post(save).get(list_saved))
        .route("/saved-snapshots/{name}", get(get_saved))
}

async fn signed_in() -> Json<Value> {
    Json(json!({"attempt_id":"done","harness_id":"codex","state":"signed_in"}))
}

async fn old_save(State(server): State<Server>) -> Json<Value> {
    server.lock_telemetry().old_saves += 1;
    Json(json!({"ok":true}))
}

async fn list_saved(State(server): State<Server>) -> Json<Value> {
    Json(json!({"snapshots":server.lock_telemetry().saved}))
}

async fn get_saved(State(server): State<Server>, Path(name): Path<String>) -> Json<Value> {
    let tel = server.lock_telemetry();
    let saved = tel.saved.iter().find(|b| b["name"] == name);
    Json(json!({"ok":true,"snapshot":saved}))
}

async fn snapshots(State(server): State<Server>) -> Json<Value> {
    let pin = server.lock_telemetry().pin_on_recheck.take();
    if let Some((n, ref id)) = pin
        && n > 0
    {
        server.lock_telemetry().pin_on_recheck = Some((n - 1, id.clone()));
    } else if let Some((_, id)) = pin
        && let Some(vm) = server.lock_sandboxes().get_mut(&id)
    {
        vm.labels["nacho_pinned"] = json!("true");
    }
    Json(json!({"snapshots":server.lock_telemetry().snapshots}))
}

async fn save(State(server): State<Server>, Json(input): Json<Value>) -> Json<Value> {
    let vm = &input["sandboxId"];
    let saved = json!({"name":input["name"],"sourceSandboxId":vm,"createdAt":"2026-01-01T00:00:01Z","snapshotId":"leaf","status":"ready"});
    let mut tel = server.lock_telemetry();
    tel.snapshots = vec![
        json!({"id":"base","sandboxId":vm,"kind":"full","chainId":"chain","generation":0}),
        json!({"id":"mid","sandboxId":vm,"kind":"incremental","chainId":"chain","generation":1,"parentSnapshotId":"base"}),
        json!({"id":"leaf","sandboxId":vm,"kind":"incremental","chainId":"chain","generation":2,"parentSnapshotId":"mid"}),
    ];
    tel.saved.push(saved.clone());
    Json(json!({"ok":true,"snapshot":saved}))
}

pub(super) async fn delete(
    State(server): State<Server>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Json<Value> {
    assert_eq!(headers["x-ascii-confirm-delete"], id);
    server.lock_telemetry().deleted.push(id.clone());
    server.lock_sandboxes().remove(&id);
    Json(json!({"ok":true,"operation":{"targetId":id,"status":"completed"}}))
}

async fn fixture(db: Option<&std::path::Path>) -> ResultBox<(Kernel, Server, Value)> {
    let server = claims::fast_server().await?;
    let kernel = release::boot(&server, db).await?;
    let cfg = json!({"api_key":"fixture","api_base":format!("http://{}",server.addr),"deployment_id":"deploy","org":"a","ready_poll_interval_ms":10});
    kv_put(&kernel, "sandbox_boat", "config", cfg).await?;
    claims::ensure(&kernel, "auth").await?;
    kv_put(
        &kernel,
        "acp_remote",
        "config",
        json!({"active_host_id":"boat"}),
    )
    .await?;
    let _: Value = call_json(
        &kernel,
        ACP_BOAT_SERVICE,
        "set_field",
        &json!({"field":"snapshot_name","snapshot_name":"legacy"}),
    )
    .await?;
    let attempt: Value = call_json(
        &kernel,
        services::ACP_REMOTE,
        "start_auth",
        &json!({"harness_id":"codex"}),
    )
    .await?;
    assert_eq!(attempt["state"], "signed_in");
    assert_eq!(server.lock_telemetry().old_saves, 0);
    assert!(server.lock_telemetry().saved.is_empty());
    let saved: Value = call_json(
        &kernel,
        ACP_BOAT_SERVICE,
        "save_saved_snapshot",
        &Value::Null,
    )
    .await?;
    assert_eq!(saved["data"]["pinned"], true);
    assert_eq!(server.lock_telemetry().saved.len(), 1);
    Ok((kernel, server, saved["data"].clone()))
}

async fn workspace_vm(
    kernel: &Kernel,
    server: &Server,
    session: &str,
    dirty: bool,
) -> ResultBox<workspace::Temp> {
    let dir = workspace::Temp::new()?;
    server.lock_telemetry().disk = Some(dir.0.clone());
    let mut req = build_long_exec_req(session);
    req.exec.code = "true".into();
    let _: SandboxExecRes = call_json(kernel, SANDBOX_BOAT_SERVICE, "exec", &req).await?;
    if dirty {
        std::fs::write(dir.0.join("workspace/hello.txt"), "uncollected")?;
    }
    let input = json!({"session_id":session});
    let changes: Value = call_json(kernel, SANDBOX_BOAT_SERVICE, "changes", &input).await?;
    assert_eq!(changes["diffs"]["hello.txt"].is_object(), dirty);
    let release: ResultBox<Value> =
        call_json(kernel, SANDBOX_BOAT_SERVICE, "release_workspace", &input).await;
    if dirty {
        assert!(release.is_err());
    } else {
        assert!(release?["released"].is_string());
    }
    server.lock_telemetry().disk = None;
    Ok(dir)
}

async fn scan(kernel: &Kernel, enabled: bool) -> ResultBox<Value> {
    call_json(
        kernel,
        SANDBOX_BOAT_SERVICE,
        "lifecycle_gc",
        &json!({"enabled":enabled,"grace_ms":500}),
    )
    .await
}

fn check_classes(report: &Value, backup: &Value) -> ResultBox<()> {
    let rows = report["resources"].as_array().ok_or("inventory")?;
    for (id, class) in [
        ("bx_e2e_1", "owned_active"),
        ("bx_e2e_2", "owned_disposable"),
        ("bx_e2e_3", "dirty"),
        ("foreign", "foreign"),
        ("partial", "ambiguous"),
        (backup["name"].as_str().ok_or("name")?, "pinned"),
        ("base", "owned_active"),
        ("mid", "owned_active"),
        ("leaf", "owned_active"),
    ] {
        let row = rows.iter().find(|r| r["id"] == id).ok_or("missing row")?;
        assert_eq!(row["classification"], class, "{id}: {row}");
    }
    Ok(())
}

#[tokio::test]
async fn explicit_backup_two_scans_and_restore() -> ResultBox<()> {
    let data = workspace::Temp::new()?;
    let db = data.0.join("lifecycle.sqlite");
    let (kernel, server, backup) = fixture(Some(&db)).await?;
    let _clean = workspace_vm(&kernel, &server, "clean", false).await?;
    let dirty = workspace_vm(&kernel, &server, "dirty", true).await?;
    server.seed_ready_sandbox("foreign", "small", 60000);
    server.seed_ready_sandbox("partial", "small", 60000);
    {
        let mut vms = server.lock_sandboxes();
        vms.get_mut("foreign").ok_or("foreign")?.labels = json!({"nacho_deployment":"other"});
        vms.get_mut("partial").ok_or("partial")?.labels = json!({"nacho_managed":"true"});
    }
    let first: Value = call_json(&kernel, SANDBOX_BOAT_SERVICE, "inventory", &Value::Null).await?;
    check_classes(&first, &backup)?;
    assert_eq!(first["enabled"], false);
    assert_eq!(first["deletion_requested"], json!([]));
    assert_eq!(scan(&kernel, true).await?["deletion_requested"], json!([]));
    assert!(server.lock_telemetry().deleted.is_empty());
    drop(kernel);
    tokio::time::sleep(Duration::from_millis(510)).await;
    let kernel = release::boot(&server, Some(&db)).await?;
    assert_eq!(
        scan(&kernel, true).await?["deletion_requested"],
        json!(["bx_e2e_2"])
    );
    assert_eq!(server.lock_telemetry().deleted, ["bx_e2e_2"]);
    assert_eq!(server.lock_telemetry().snapshots.len(), 3);
    assert_eq!(
        std::fs::read_to_string(dirty.0.join("workspace/hello.txt"))?,
        "uncollected"
    );
    restore(&kernel, &server, &backup).await
}

async fn restore(kernel: &Kernel, server: &Server, backup: &Value) -> ResultBox<()> {
    let restored: Value =
        call_json(kernel, ACP_BOAT_SERVICE, "restore_saved_snapshot", backup).await?;
    let id = restored["data"]["sandbox_id"].as_str().ok_or("restored")?;
    let ep = claims::ensure(kernel, "restored").await?;
    assert!(ep.endpoint_url.ends_with(id));
    let vms = server.lock_sandboxes();
    let labels = &vms.get(id).ok_or("vm")?.labels;
    assert_eq!(labels["nacho_deployment"], "deploy");
    assert_eq!(labels["nacho_org"], "a");
    assert_eq!(labels["nacho_role"], "acp-proxy");
    assert_eq!(labels["nacho_restored_from"], backup["name"]);
    assert_eq!(vms.len(), 5);
    Ok(())
}

#[tokio::test]
async fn interrupted_scan_resets_grace_and_late_pin_blocks_deletion() -> ResultBox<()> {
    let (kernel, server, _) = fixture(None).await?;
    let _clean = workspace_vm(&kernel, &server, "clean", false).await?;
    let first = scan(&kernel, true).await?;
    server.lock_telemetry().fail_list_at = Some(1);
    assert!(scan(&kernel, true).await.is_err());
    server.lock_telemetry().fail_list_at = None;
    tokio::time::sleep(Duration::from_millis(510)).await;
    let next = scan(&kernel, true).await?;
    assert_eq!(next["deletion_requested"], json!([]));
    assert_ne!(first["observed_at_ms"], next["observed_at_ms"]);
    tokio::time::sleep(Duration::from_millis(510)).await;
    server.lock_telemetry().pin_on_recheck = Some((1, "bx_e2e_2".into()));
    assert!(scan(&kernel, true).await.is_err());
    let pinned = scan(&kernel, true).await?;
    assert!(
        pinned["resources"]
            .as_array()
            .ok_or("resources")?
            .iter()
            .any(|v| v["id"] == "bx_e2e_2" && v["classification"] == "pinned")
    );
    server.lock_telemetry().next_get_status = Some(StatusCode::SERVICE_UNAVAILABLE);
    assert!(scan(&kernel, true).await.is_err());
    assert!(server.lock_telemetry().deleted.is_empty());
    Ok(())
}

#[tokio::test]
async fn replaced_or_unready_backup_cannot_be_restored() -> ResultBox<()> {
    let (kernel, server, backup) = fixture(None).await?;
    for (status, id) in [("saving", "leaf"), ("ready", "replacement")] {
        {
            let mut tel = server.lock_telemetry();
            tel.saved[0]["status"] = json!(status);
            tel.saved[0]["snapshotId"] = json!(id);
        }
        let result: ResultBox<Value> =
            call_json(&kernel, ACP_BOAT_SERVICE, "restore_saved_snapshot", &backup).await;
        assert!(result.is_err());
    }
    assert_eq!(server.lock_telemetry().create_bodies.len(), 1);
    Ok(())
}
