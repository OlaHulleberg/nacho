use super::*;
use std::fs;
use std::path::{Path as Disk, PathBuf};
use std::process::Command;

#[path = "workspace/upload.rs"]
mod upload;

pub(super) struct Temp(pub(super) PathBuf);

impl Temp {
    pub(super) fn new() -> Result<Self, Box<dyn Error>> {
        let root = std::env::temp_dir().join(format!("workspace-{}", getrandom::u64()?));
        fs::create_dir(&root)?;
        Ok(Self(root))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn stage(disk: &Disk, body: &Value) -> Result<(), Box<dyn Error>> {
    let name = body["path"]
        .as_str()
        .and_then(|p| p.strip_prefix("/tmp/"))
        .ok_or("invalid path")?;
    assert!(name.starts_with("nacho-") && !name.contains('/'));
    fs::write(
        disk.join(name),
        body["content"].as_str().ok_or("missing content")?,
    )?;
    Ok(())
}

pub(super) fn execute(disk: &Disk, cmd: &str) -> (StatusCode, Json<Value>) {
    let command = if cmd == "true" {
        cmd.to_owned()
    } else {
        let script = include_str!("../../../../plugins/sandbox-boat/src/workspace.py");
        let op = cmd.split_whitespace().nth(3).unwrap_or_default();
        assert!(op.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_eq!(
            cmd,
            format!("python3 - /home/user/workspace {op} <<'NACHO_PY'\n{script}\nNACHO_PY")
        );
        cmd.replace(
            "/home/user/workspace",
            &disk.join("workspace").to_string_lossy(),
        )
        .replace("/tmp/nacho-", &disk.join("nacho-").to_string_lossy())
    };
    let Ok(out) = Command::new("sh")
        .args(["-c", &command])
        .current_dir(disk)
        .output()
    else {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(Value::Null));
    };
    (
        StatusCode::OK,
        Json(json!({
            "ok":true, "exitCode":out.status.code(),
            "stdout":String::from_utf8_lossy(&out.stdout), "stderr":String::from_utf8_lossy(&out.stderr)
        })),
    )
}

async fn fixture(disk: &Disk) -> Result<(Kernel, Arc<MockBoatState>), Box<dyn Error>> {
    let server = claims::fast_server().await?;
    server.lock_telemetry().disk = Some(disk.to_owned());
    let (kernel, _) = boot_full_kernel(None).await?;
    kv_put(
        &kernel,
        "sandbox_boat",
        "config",
        json!({
            "api_key":"boat_fixture","api_base":format!("http://{}",server.addr),
            "deployment_id":"local","ready_poll_interval_ms":10
        }),
    )
    .await?;
    Ok((kernel, server))
}

async fn run(kernel: &Kernel, req: &SandboxExecReq) -> Result<SandboxExecRes, Box<dyn Error>> {
    call_json(kernel, SANDBOX_BOAT_SERVICE, "exec", req).await
}

async fn changes(kernel: &Kernel) -> Result<Value, Box<dyn Error>> {
    call_json(
        kernel,
        SANDBOX_BOAT_SERVICE,
        "changes",
        &json!({"session_id":"ws"}),
    )
    .await
}

fn bundle(root: &Disk) -> Result<String, Box<dyn Error>> {
    use base64::Engine;
    let source = root.join("repo");
    fs::create_dir(&source)?;
    fs::write(source.join("tracked"), "initial\n")?;
    let cmd = "git init -q && git add tracked && \
        git -c user.name=test -c user.email=test@example.com commit -qm initial && \
        git bundle create ../repo.bundle HEAD";
    let result = Command::new("sh")
        .args(["-c", cmd])
        .current_dir(source)
        .output()?;
    assert!(result.status.success());
    Ok(base64::engine::general_purpose::STANDARD.encode(fs::read(root.join("repo.bundle"))?))
}

#[tokio::test]
async fn failed_bundle_stops_exec_and_retry_hydrates_real_checkout() -> Result<(), Box<dyn Error>> {
    let temp = Temp::new()?;
    let (kernel, _) = fixture(&temp.0).await?;
    let mut req = build_long_exec_req("ws");
    req.exec.code = "true".into();
    req.exec.hydration = Some(nacho_contracts::exec::RepoHydration {
        bundle_base64: Some("YmFk".into()),
        ..Default::default()
    });
    assert!(
        run(&kernel, &req)
            .await
            .unwrap_err()
            .to_string()
            .contains("Workspace command failed")
    );
    assert!(!temp.0.join(".nacho-baseline.json").exists());
    let repo = req.exec.hydration.as_mut().unwrap();
    repo.bundle_base64 = Some(bundle(&temp.0)?);
    repo.patch = Some("invalid patch".into());
    assert!(run(&kernel, &req).await.is_err());
    req.exec.hydration.as_mut().unwrap().patch=Some("diff --git a/tracked b/tracked\n--- a/tracked\n+++ b/tracked\n@@ -1 +1 @@\n-initial\n+patched\n".into());
    run(&kernel, &req).await?;
    assert_eq!(
        fs::read_to_string(temp.0.join("workspace/tracked"))?,
        "patched\n"
    );
    assert_eq!(changes(&kernel).await?["files"], json!({}));
    Ok(())
}

#[tokio::test]
async fn archived_edits_survive_conflicting_sync_and_remain_collectible()
-> Result<(), Box<dyn Error>> {
    let temp = Temp::new()?;
    let (kernel, server) = fixture(&temp.0).await?;
    let mut req = build_long_exec_req("ws");
    req.exec.code = "true".into();
    req.exec
        .workspace_files
        .insert("gone".into(), "delete me\n".into());
    run(&kernel, &req).await?;
    let root = temp.0.join("workspace");
    fs::write(root.join("hello.txt"), "remote\n")?;
    fs::write(root.join("new file"), "new\n")?;
    fs::remove_file(root.join("gone"))?;
    for sb in server.lock_sandboxes().values_mut() {
        sb.archive_after = SystemTime::now();
    }
    assert!(changes(&kernel).await.is_err());
    assert_eq!(server.lock_telemetry().resume_calls, 0);
    req.exec
        .workspace_files
        .insert("hello.txt".into(), "local".into());
    req.exec
        .workspace_files
        .insert("first".into(), "untouched".into());
    let err = run(&kernel, &req).await.unwrap_err();
    assert!(
        err.to_string().contains("Workspace conflict: hello.txt"),
        "{err}"
    );
    assert_eq!(server.lock_telemetry().resume_calls, 1);
    assert!(!root.join("first").exists());
    let delta = changes(&kernel).await?;
    assert_eq!(
        delta["files"],
        json!({"hello.txt":"remote\n","new file":"new\n"})
    );
    assert_eq!(delta["deleted_files"], json!(["gone"]));
    assert_eq!(delta["status"]["total_deletions"], 2);
    assert_eq!(delta["status"]["total_additions"], 2);
    assert!(
        delta["diffs"]["hello.txt"]["unified"]
            .as_str()
            .unwrap()
            .contains("-world\n")
    );
    assert_eq!(delta["diffs"]["gone"]["lines"][0]["text"], "delete me");
    assert_eq!(delta["diffs"]["new file"]["lines"][0]["kind"], "add");
    assert_eq!(changes(&kernel).await?, delta);
    req.exec
        .workspace_files
        .insert("hello.txt".into(), "remote\n".into());
    req.exec.workspace_files.remove("gone");
    run(&kernel, &req).await?;
    assert_eq!(
        changes(&kernel).await?["files"],
        json!({"new file":"new\n"})
    );
    Ok(())
}

#[tokio::test]
async fn legacy_baseline_uses_verified_inputs_instead_of_dirty_disk() -> Result<(), Box<dyn Error>>
{
    let temp = Temp::new()?;
    let (kernel, server) = fixture(&temp.0).await?;
    let mut req = build_long_exec_req("ws");
    req.exec.code = "true".into();
    run(&kernel, &req).await?;
    fs::remove_file(temp.0.join(".nacho-baseline.json"))?;
    fs::write(temp.0.join("workspace/hello.txt"), "uncollected")?;
    let id = server
        .lock_sandboxes()
        .keys()
        .next()
        .cloned()
        .ok_or("missing vm")?;
    kv_put(
        &kernel,
        "sandbox_boat_sessions",
        "ws",
        json!({
            "sandbox_id":id, "hydrated":true,"synced_hashes":{"hello.txt":0x4f59_ff5e_730c_8af3_u64}
        }),
    )
    .await?;
    req.exec
        .workspace_files
        .insert("hello.txt".into(), "different".into());
    assert!(run(&kernel, &req).await.is_err());
    req.exec
        .workspace_files
        .insert("hello.txt".into(), "world".into());
    run(&kernel, &req).await?;
    let delta = changes(&kernel).await?;
    assert_eq!(delta["files"]["hello.txt"], "uncollected");
    assert_eq!(delta["diffs"]["hello.txt"]["lines"][0]["text"], "world");
    Ok(())
}
