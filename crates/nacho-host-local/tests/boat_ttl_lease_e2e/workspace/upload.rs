use super::*;
use sha2::{Digest, Sha256};

const RUNTIME: &str = "service.runtime.cloudflare";

#[derive(Default)]
struct Remote {
    attempts: usize,
    drop_batch: Option<usize>,
    staged: BTreeMap<String, Value>,
    pending: Value,
    committed: Value,
    changes: Value,
    lose_commit: bool,
    wrong_ack: bool,
}
type Server = Arc<Mutex<Remote>>;

async fn stage(
    State(server): State<Server>,
    Json(batch): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let mut remote = server.lock().unwrap_or_else(|e| e.into_inner());
    remote.attempts += 1;
    if remote.drop_batch == Some(remote.attempts) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"dropped batch"})),
        );
    }
    let mut ack = json!({"revision":batch["revision"],"staged":{}});
    for (name, text) in batch["files"].as_object().into_iter().flatten() {
        let text = text.as_str().unwrap_or_default();
        let stamp =
            json!({"sha256":format!("{:x}",Sha256::digest(text.as_bytes())),"size":text.len()});
        remote.staged.insert(name.clone(), stamp.clone());
        ack["staged"][name] = stamp;
    }
    remote.pending = json!({"revision":batch["revision"],"staged":remote.staged});
    if remote.wrong_ack {
        ack["staged"] = json!({});
    }
    (StatusCode::OK, Json(ack))
}

async fn commit(State(server): State<Server>, Json(body): Json<Value>) -> Json<Value> {
    let mut remote = server.lock().unwrap_or_else(|e| e.into_inner());
    let manifest = &body["manifest"];
    for (name, stamp) in manifest["files"].as_object().into_iter().flatten() {
        assert_eq!(remote.staged.get(name), Some(stamp));
    }
    remote.committed = manifest.clone();
    remote.pending = Value::Null;
    if remote.lose_commit {
        return Json(json!({"ok":true}));
    }
    Json(json!({"committed":manifest}))
}

async fn configure(kernel: &Kernel, server: Server, root: &Disk) -> Result<String, Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let router = Router::new()
        .route(
            "/sessions/ws/workspace/manifest",
            get(|State(s): State<Server>| async move {
                let state = s.lock().unwrap_or_else(|e| e.into_inner());
                Json(json!({"committed":state.committed,"pending":state.pending}))
            }),
        )
        .route("/sessions/ws/workspace/batch", post(stage))
        .route("/sessions/ws/workspace/commit", post(commit))
        .route(
            "/sessions/ws/changes",
            get(|State(s): State<Server>| async move {
                Json(s.lock().unwrap_or_else(|e| e.into_inner()).changes.clone())
            }),
        )
        .route(
            "/sessions/ws/turn",
            post(|| async {
                Json(
                    json!({"session_id":"ws","turn_id":1,"step":1,"steps_executed":1,
              "phase":{"phase":"completed","answer":"ok"}}),
                )
            }),
        )
        .route(
            "/sessions/ws/events",
            get(|| async { Json(json!({"events":[]})) }),
        )
        .with_state(server);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    kv_put(kernel, "project_session_roots", "ws", json!(root)).await?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    kv_put(kernel,"runtime_cf","config",json!({
        "account":"fixture","worker_url":url,"api_token":"fixture","worker_api":5,
        "observed":{"capabilities":["pool_revisions_v1"],"observed_at_ms":now,"highest_sequence":0,"worker_api":5}
    })).await?;
    Ok(format!("workspace_receipt:{url}:ws"))
}

async fn receipt(kernel: &Kernel, key: &str) -> Result<Value, Box<dyn Error>> {
    let result: Value = call_json(
        kernel,
        services::STORAGE,
        "kv_get",
        &json!({"namespace":"runtime_cf","key":key}),
    )
    .await?;
    Ok(result["value"].clone())
}

async fn turn(kernel: &Kernel) -> Result<Value, Box<dyn Error>> {
    call_json(kernel,RUNTIME,"run_turn",&json!({"session_id":"ws","prompt":"test","model_config":{"provider":"test","model":"test"}})).await
}

#[tokio::test]
async fn dropped_batch_prevents_sync_and_retry_commits_then_tracks_deletion()
-> Result<(), Box<dyn Error>> {
    let temp = Temp::new()?;
    let (kernel, _) = boot_full_kernel(None).await?;
    let server = Server::default();
    let key = configure(&kernel, server.clone(), &temp.0).await?;
    server.lock().unwrap().drop_batch = Some(2);
    for n in 0..301 {
        fs::write(temp.0.join(format!("file {n}")), "abc")?;
    }
    let err = turn(&kernel).await.unwrap_err();
    assert!(err.to_string().contains("dropped batch"), "{err}");
    assert!(receipt(&kernel, &key).await?.is_null());
    assert!(
        server
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .committed
            .is_null()
    );
    turn(&kernel).await?;
    let old = receipt(&kernel, &key).await?;
    assert_eq!(old["files"].as_object().unwrap().len(), 301);
    assert_eq!(
        old,
        server.lock().unwrap_or_else(|e| e.into_inner()).committed
    );
    assert_eq!(server.lock().unwrap_or_else(|e| e.into_inner()).attempts, 3);
    fs::remove_file(temp.0.join("file 4"))?;
    turn(&kernel).await?;
    let next = receipt(&kernel, &key).await?;
    assert_eq!(next["parent"], old["revision"]);
    assert_eq!(next["deleted_files"], json!(["file 4"]));
    assert_eq!(
        next,
        server.lock().unwrap_or_else(|e| e.into_inner()).committed
    );
    Ok(())
}

#[tokio::test]
async fn pull_conflict_preserves_both_edits_and_defers_deletions() -> Result<(), Box<dyn Error>> {
    let local = Temp::new()?;
    let vm = Temp::new()?;
    let (kernel, _server) = fixture(&vm.0).await?;
    let server = Server::default();
    configure(&kernel, server.clone(), &local.0).await?;
    fs::write(local.0.join("hello.txt"), "world")?;
    fs::write(local.0.join("gone"), "remove")?;
    turn(&kernel).await?;
    let mut req = build_long_exec_req("ws");
    req.exec.code = "true".into();
    req.exec
        .workspace_files
        .insert("gone".into(), "remove".into());
    run(&kernel, &req).await?;
    fs::write(vm.0.join("workspace/hello.txt"), "remote")?;
    fs::remove_file(vm.0.join("workspace/gone"))?;
    fs::write(local.0.join("hello.txt"), "local")?;
    let delta = changes(&kernel).await?;
    server.lock().unwrap_or_else(|e| e.into_inner()).changes = delta;
    let pull = || async {
        call_json::<_, Value>(
            &kernel,
            RUNTIME,
            "pull_changes",
            &json!({"session_id":"ws"}),
        )
        .await
    };
    assert!(pull().await.unwrap_err().to_string().contains("hello.txt"));
    assert_eq!(fs::read_to_string(local.0.join("hello.txt"))?, "local");
    assert_eq!(fs::read_to_string(local.0.join("gone"))?, "remove");
    assert_eq!(changes(&kernel).await?["files"]["hello.txt"], "remote");
    fs::write(local.0.join("hello.txt"), "world")?;
    pull().await?;
    assert_eq!(fs::read_to_string(local.0.join("hello.txt"))?, "remote");
    assert!(!local.0.join("gone").exists());
    Ok(())
}

#[tokio::test]
async fn wrong_batch_ack_and_lost_commit_ack_require_explicit_reconciliation()
-> Result<(), Box<dyn Error>> {
    let temp = Temp::new()?;
    let (kernel, _) = boot_full_kernel(None).await?;
    let server = Server::default();
    let key = configure(&kernel, server.clone(), &temp.0).await?;
    fs::write(temp.0.join("one"), "hello")?;
    server.lock().unwrap().wrong_ack = true;
    assert!(turn(&kernel).await.is_err());
    assert!(receipt(&kernel, &key).await?.is_null());
    assert!(server.lock().unwrap().committed.is_null());
    server.lock().unwrap().lose_commit = true;
    assert!(turn(&kernel).await.is_err());
    assert!(receipt(&kernel, &key).await?.is_null());
    let committed = server.lock().unwrap().committed.clone();
    assert!(!committed.is_null());
    turn(&kernel).await?;
    assert_eq!(receipt(&kernel, &key).await?, committed);
    assert_eq!(server.lock().unwrap().attempts, 1);
    Ok(())
}

#[tokio::test]
async fn binary_files_do_not_abort_turns_or_delete_prior_text() -> Result<(), Box<dyn Error>> {
    let temp = Temp::new()?;
    let (kernel, _) = boot_full_kernel(None).await?;
    let server = Server::default();
    let key = configure(&kernel, server.clone(), &temp.0).await?;
    let bytes = [0xff, 0xfe, 0, 0x80];
    for name in ["image.webp", "unknown"] {
        fs::write(temp.0.join(name), bytes)?;
    }
    fs::write(temp.0.join("icon.WeBp"), "binary extension")?;
    fs::write(temp.0.join("README"), "first")?;
    fs::write(temp.0.join("changes"), "text")?;
    turn(&kernel).await?;
    let first = receipt(&kernel, &key).await?;
    assert_eq!(first["files"].as_object().unwrap().len(), 2);
    assert_eq!(first["files"]["README"]["size"], 5);
    assert_eq!(first["files"]["changes"]["size"], 4);
    assert_eq!(first["deleted_files"], json!([]));
    fs::write(temp.0.join("changes"), bytes)?;
    fs::write(temp.0.join("more.txt"), "next")?;
    fs::remove_file(temp.0.join("README"))?;
    turn(&kernel).await?;
    let next = receipt(&kernel, &key).await?;
    assert_eq!(next["files"]["changes"], first["files"]["changes"]);
    assert_eq!(next["files"]["more.txt"]["size"], 4);
    assert_eq!(next["deleted_files"], json!(["README"]));
    assert_eq!(next, server.lock().unwrap().committed);
    Ok(())
}
