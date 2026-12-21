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
    if remote.pending["revision"] != batch["revision"] {
        remote.staged.clear();
    }
    let mut ack = json!({"revision":batch["revision"],"staged":{}});
    for (name, text) in batch["files"].as_object().into_iter().flatten() {
        let text = text.as_str().unwrap_or_default();
        let stamp =
            json!({"sha256":hex_lower(Sha256::digest(text.as_bytes())),"size":text.len()});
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
    let old = &remote.committed;
    assert_eq!(
        manifest["parent"],
        old["revision"].as_str().unwrap_or_default()
    );
    let deleted: Vec<_> = old["files"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, _)| manifest["files"][name].is_null().then_some(name))
        .collect();
    assert_eq!(manifest["deleted_files"], json!(deleted));
    for (name, stamp) in manifest["files"].as_object().into_iter().flatten() {
        if old["files"][name] != *stamp {
            assert_eq!(remote.staged.get(name), Some(stamp));
        }
    }
    remote.staged.clear();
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
            "/sessions/ws/turn/stream",
            post(|headers: HeaderMap| async move {
                assert_eq!(headers["authorization"], "Bearer ndev_test");
                let done = json!({"type":"done","turn":{
                    "session_id":"ws","turn_id":1,"step":1,"steps_executed":1,
                    "phase":{"phase":"completed","answer":"ok"}
                }});
                (
                    [("content-type", "text/event-stream")],
                    format!("data: {done}\n\n"),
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
        "account":"fixture","worker_url":url,"device_id":"dev_test","api_token":"ndev_test","worker_api":6,
        "observed":{"capabilities":["pool_revisions_v1"],"observed_at_ms":now,"highest_sequence":0,"worker_api":6}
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

async fn reset_thread_sync(kernel: &Kernel, receipt_key: &str) -> Result<(), Box<dyn Error>> {
    let marker = receipt_key.replace(
        "workspace_receipt:",
        "workspace_sync_initialized:",
    );
    let _: Value = call_json(
        kernel,
        services::STORAGE,
        "kv_delete",
        &json!({"namespace":"runtime_cf","key":marker}),
    )
    .await?;
    Ok(())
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
    turn(&kernel).await?;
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
    reset_thread_sync(&kernel, &key).await?;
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
    turn(&kernel).await?;
    assert!(receipt(&kernel, &key).await?.is_null());
    assert!(server.lock().unwrap().committed.is_null());
    server.lock().unwrap().lose_commit = true;
    turn(&kernel).await?;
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
    reset_thread_sync(&kernel, &key).await?;
    turn(&kernel).await?;
    let next = receipt(&kernel, &key).await?;
    assert_eq!(next["files"]["changes"], first["files"]["changes"]);
    assert_eq!(next["files"]["more.txt"]["size"], 4);
    assert_eq!(next["deleted_files"], json!(["README"]));
    assert_eq!(next, server.lock().unwrap().committed);
    Ok(())
}

#[tokio::test]
async fn large_files_commit_and_oversized_files_preserve_prior_stamps() -> Result<(), Box<dyn Error>>
{
    let temp = Temp::new()?;
    let (kernel, _) = boot_full_kernel(None).await?;
    let server = Server::default();
    let key = configure(&kernel, server.clone(), &temp.0).await?;
    let limit = 1_536 * 1024;
    let oversized = "x".repeat(limit + 1);
    fs::write(temp.0.join("Cargo.lock"), "l".repeat(300 * 1024))?;
    fs::write(temp.0.join("maximum"), "m".repeat(limit))?;
    fs::write(temp.0.join("skipped"), &oversized)?;
    fs::write(temp.0.join("escaped"), "\0".repeat(400 * 1024))?;
    fs::write(temp.0.join("gone"), "remove")?;
    turn(&kernel).await?;
    let first = receipt(&kernel, &key).await?;
    assert_eq!(first["files"].as_object().unwrap().len(), 3);
    assert_eq!(first["files"]["Cargo.lock"]["size"], 300 * 1024);
    assert_eq!(first["files"]["maximum"]["size"], limit);
    assert_eq!(first, server.lock().unwrap().committed);

    fs::write(temp.0.join("Cargo.lock"), oversized)?;
    fs::remove_file(temp.0.join("gone"))?;
    fs::write(temp.0.join("next"), "ok")?;
    reset_thread_sync(&kernel, &key).await?;
    turn(&kernel).await?;
    let next = receipt(&kernel, &key).await?;
    assert_eq!(next["files"]["Cargo.lock"], first["files"]["Cargo.lock"]);
    assert_eq!(next["deleted_files"], json!(["gone"]));
    assert_eq!(next, server.lock().unwrap().committed);

    fs::remove_file(temp.0.join("skipped"))?;
    fs::remove_file(temp.0.join("Cargo.lock"))?;
    reset_thread_sync(&kernel, &key).await?;
    turn(&kernel).await?;
    let last = receipt(&kernel, &key).await?;
    assert_eq!(last["deleted_files"], json!(["Cargo.lock"]));
    assert_eq!(last, server.lock().unwrap().committed);
    Ok(())
}

#[tokio::test]
async fn large_inventory_reaches_the_worker_without_truncation() -> Result<(), Box<dyn Error>> {
    let temp = Temp::new()?;
    let (kernel, _) = boot_full_kernel(None).await?;
    let server = Server::default();
    let key = configure(&kernel, server.clone(), &temp.0).await?;
    for n in 0..1_501 {
        fs::write(temp.0.join(format!("file-{n:045}")), "ok")?;
    }
    turn(&kernel).await?;
    let committed = receipt(&kernel, &key).await?;
    assert_eq!(committed["files"].as_object().unwrap().len(), 1_501);
    assert_eq!(committed, server.lock().unwrap().committed);
    Ok(())
}

#[tokio::test]
#[ignore = "requires a local Nacho checkout"]
async fn nacho_checkout_uploads_the_desktop_lockfile() -> Result<(), Box<dyn Error>> {
    let root = Disk::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()?;
    let (kernel, _) = boot_full_kernel(None).await?;
    let server = Server::default();
    let key = configure(&kernel, server.clone(), &root).await?;
    turn(&kernel).await?;
    let committed = receipt(&kernel, &key).await?;
    assert_eq!(committed, server.lock().unwrap().committed);
    let files = committed["files"].as_object().unwrap();
    for path in [
        "crates/nacho-gpui/Cargo.lock",
        "plugins/plugin-repos/worker/src/storefront/art.css",
    ] {
        let bytes = fs::read(root.join(path))?;
        let hash = hex_lower(Sha256::digest(&bytes));
        assert_eq!(files[path], json!({"sha256":hash,"size":bytes.len()}));
        println!("{path} committed {} bytes", bytes.len());
    }
    println!(
        "{} files, {} receipt bytes",
        files.len(),
        serde_json::to_vec(&committed)?.len()
    );
    Ok(())
}

fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
