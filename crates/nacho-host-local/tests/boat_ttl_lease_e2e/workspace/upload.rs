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
        let stamp = json!({"sha256":hex_lower(Sha256::digest(text.as_bytes())),"size":text.len()});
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
            let mut content = stamp.clone();
            if let Some(stamp) = content.as_object_mut() {
                stamp.remove("mode");
            }
            assert_eq!(remote.staged.get(name), Some(&content));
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
    let marker = receipt_key.replace("workspace_receipt:", "workspace_sync_initialized:");
    let _: Value = call_json(
        kernel,
        services::STORAGE,
        "kv_delete",
        &json!({"namespace":"runtime_cf","key":marker}),
    )
    .await?;
    Ok(())
}

fn rerun_without_git_env() -> Result<bool, Box<dyn Error>> {
    let mut keys = std::env::vars_os()
        .map(|(key, _)| key)
        .filter(|key| {
            let name = key.to_string_lossy();
            name.starts_with("NACHO_GIT_") || name.starts_with("GIT_CONFIG_")
        })
        .peekable();
    if keys.peek().is_none() {
        return Ok(false);
    }
    let thread = std::thread::current();
    let name = thread
        .name()
        .filter(|name| name.contains("::"))
        .ok_or("missing test name")?;
    let mut child = std::process::Command::new(std::env::current_exe()?);
    for key in keys {
        child.env_remove(key);
    }
    assert!(
        child
            .args(["--exact", name, "--include-ignored"])
            .status()?
            .success()
    );
    Ok(true)
}

#[tokio::test]
async fn dropped_batch_prevents_sync_and_retry_commits_then_tracks_deletion()
-> Result<(), Box<dyn Error>> {
    if rerun_without_git_env()? {
        return Ok(());
    }
    let temp = Temp::new()?;
    let (kernel, _) = boot_full_kernel(None).await?;
    let server = Server::default();
    let key = configure(&kernel, server.clone(), &temp.0).await?;
    server.lock().unwrap().drop_batch = Some(2);
    for n in 0..301 {
        fs::write(temp.0.join(format!("file {n}")), "abc")?;
    }
    #[cfg(unix)]
    fs::set_permissions(
        temp.0.join("file 0"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )?;
    assert!(turn(&kernel).await.is_err());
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
    #[cfg(unix)]
    {
        assert_eq!(old["files"]["file 0"]["mode"], 0o100755);
        assert_eq!(old["files"]["file 1"]["mode"], 0o100644);
    }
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
async fn journal_pull_backs_up_local_edit_before_applying_remote_changes()
-> Result<(), Box<dyn Error>> {
    if rerun_without_git_env()? {
        return Ok(());
    }
    let local = Temp::new()?;
    let (kernel, _) = boot_full_kernel(None).await?;
    let server = Server::default();
    configure(&kernel, server.clone(), &local.0).await?;
    fs::write(local.0.join("hello.txt"), "world")?;
    fs::write(local.0.join("gone"), "remove")?;
    fs::write(local.0.join("untouched"), "v1")?;
    turn(&kernel).await?;
    fs::write(local.0.join("hello.txt"), "local")?;
    fs::write(local.0.join("untouched"), "v2")?;
    fs::write(local.0.join("recreated"), "local")?;
    server.lock().unwrap_or_else(|e| e.into_inner()).changes = json!({"full":false,"files":{"hello.txt":"remote","untouched":"v1"},"deleted_files":["gone","gone","recreated"],"cursor":[2,1]});
    let _: Value = call_json(
        &kernel,
        RUNTIME,
        "pull_changes",
        &json!({"session_id":"ws"}),
    )
    .await?;
    let backup = fs::read_dir(local.0.join(".nacho/conflicts/local"))?
        .next()
        .ok_or("missing conflict backup")??
        .path();
    assert_eq!(fs::read_to_string(backup.join("hello.txt"))?, "local");
    assert_eq!(fs::read_to_string(local.0.join("hello.txt"))?, "remote");
    assert!(!local.0.join("gone").exists());
    assert_eq!(fs::read_to_string(local.0.join("untouched"))?, "v2");
    assert_eq!(fs::read_to_string(local.0.join("recreated"))?, "local");
    server.lock().unwrap_or_else(|e| e.into_inner()).changes =
        json!({"full":false,"files":{"hello.txt":"updated"},"deleted_files":[],"cursor":[2,2]});
    let _: Value = call_json(
        &kernel,
        RUNTIME,
        "pull_changes",
        &json!({"session_id":"ws"}),
    )
    .await?;
    assert_eq!(fs::read_to_string(local.0.join("hello.txt"))?, "updated");
    assert_eq!(
        fs::read_dir(local.0.join(".nacho/conflicts/local"))?.count(),
        1
    );
    assert_eq!(fs::read_to_string(backup.join("hello.txt"))?, "local");
    Ok(())
}

#[tokio::test]
#[ignore = "requires a local Nacho checkout"]
async fn nacho_checkout_uploads_the_desktop_lockfile() -> Result<(), Box<dyn Error>> {
    if rerun_without_git_env()? {
        return Ok(());
    }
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
        assert_eq!(files[path]["sha256"], hash);
        assert_eq!(files[path]["size"], bytes.len());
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
