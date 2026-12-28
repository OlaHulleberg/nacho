use super::{call_json, new_test_app};
use crate::{router, state::AppState};
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode},
};
use serde_json::{Value, json};
use std::time::Duration;
use tower::ServiceExt;

async fn post(app: &Router, route: &str, body: Value) -> Value {
    let (status, value) =
        call_json(app, Method::POST, &format!("/ws/v2/{route}"), Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    value
}
async fn blobs(app: &Router) -> Result<(), Box<dyn std::error::Error>> {
    let key = nacho_workspace::cas::hash(b"blob");
    let path = format!("/ws/v2/blob/{key}");
    let req = Request::put(&path).body(Body::from("blob"))?;
    assert_eq!(app.clone().oneshot(req).await?.status(), StatusCode::OK);
    let (status, value) = call_json(app, Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value, "blob");
    Ok(())
}
#[tokio::test]
async fn workspace_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
    let (dir, app) = new_test_app();
    let (_, health) = call_json(&app, Method::GET, "/health", None).await;
    assert_eq!(health["capabilities"][0], "workspace_v2");
    assert_eq!(health["workspace_info"]["boot_id"], health["boot_id"]);
    blobs(&app).await?;
    assert_eq!(post(&app, "attach", json!({"epoch":7})).await["epoch"], 7);
    post(&app, "fs/write", json!({"path":"p","content":"one"})).await;
    post(&app, "fs/write", json!({"path":"p/q","content":"two"})).await;
    assert_eq!(
        post(&app, "fs/stat", json!({"path":"p"})).await["kind"],
        "dir"
    );
    post(&app, "fs/write", json!({"path":"p","content":"three"})).await;
    post(
        &app,
        "fs/edit",
        json!({"path":"p","old_text":"three","new_text":"four"}),
    )
    .await;
    assert_eq!(
        post(&app, "fs/read", json!({"path":"p"})).await["content"],
        "four"
    );
    assert_eq!(
        post(&app, "fs/list", json!({})).await["paths"],
        json!(["p"])
    );
    let c = post(&app, "commit", json!({"actor":"test","reason":"edit"})).await;
    assert_eq!(c["head_seq"], 1);
    assert_eq!(
        post(&app, "changes", json!({"seq":0})).await["commits"][0],
        c["commit"]
    );
    post(&app, "fs/delete", json!({"path":"p"})).await;
    drop(app);
    let d = dir.path();
    let app = router(AppState::new(
        d.join("workspace"),
        d.join("cargo"),
        d.join("persist"),
        d.join("tmp"),
    ));
    let info = post(&app, "info", json!({})).await;
    assert_eq!(info["epoch"], 7);
    assert_eq!(info["head_seq"], 2);
    assert_eq!(
        post(&app, "changes", json!({"seq":1})).await["commits"][0]["reason"],
        "recovered"
    );
    Ok(())
}

#[tokio::test]
async fn exec_timeout_terminates_group_and_bounds_pipe_drain()
-> Result<(), Box<dyn std::error::Error>> {
    let (dir, app) = new_test_app();
    for (cmd, code) in [
        ("(sleep 1.5; touch escaped) & echo ready; wait", 124),
        ("sleep 5 & echo ready", 0),
    ] {
        let body = json!({"command":cmd,"timeout_ms":1000});
        let (status, result) = tokio::time::timeout(
            Duration::from_secs(3),
            call_json(&app, Method::POST, "/exec", Some(body)),
        )
        .await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(result["exit_code"], code);
        assert_eq!(result["stdout"], "ready\n");
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!dir.path().join("workspace/escaped").exists());
    Ok(())
}

#[tokio::test]
async fn binary_writes_and_missing_edits() {
    let (_dir, app) = new_test_app();
    post(&app, "fs/write", json!({"path":"raw","bytes":[255,0]})).await;
    let result = post(&app, "fs/read", json!({"path":"raw"})).await;
    assert_eq!(result["bytes"], json!([255, 0]));
    assert!(result["content"].is_null());
    post(&app, "fs/write", json!({"path":"f","content":"text"})).await;
    let result = post(
        &app,
        "fs/edit",
        json!({"path":"f","old_text":"missing","new_text":"x"}),
    )
    .await;
    assert_eq!(result["error_code"], "old_text_not_found");
}

#[tokio::test]
async fn stale_owner_cannot_exec_or_commit() {
    let (dir, app) = new_test_app();
    post(&app, "attach", json!({"epoch":3})).await;
    let denied = json!({"workspace_epoch":2,"command":"touch stale"});
    let (status, _) = call_json(&app, Method::POST, "/exec", Some(denied)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(!dir.path().join("workspace/stale").exists());
    let allowed = json!({"workspace_epoch":3,"command":"echo yes > log"});
    let (status, result) = call_json(&app, Method::POST, "/exec", Some(allowed)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["file_changes"], json!({}));
    let body = json!({"epoch":2,"actor":"test","reason":"exec"});
    let (status, _) = call_json(&app, Method::POST, "/ws/v2/commit", Some(body)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let body = json!({"epoch":3,"actor":"test","reason":"exec"});
    let result = post(&app, "commit", body).await;
    assert_eq!(result["commit"]["changes"][0]["path"], "log");
}

#[tokio::test]
async fn overlay_reattaches_after_destroy() -> Result<(), Box<dyn std::error::Error>> {
    let (dir, app) = new_test_app();
    let first = post(&app, "attach", json!({"epoch":4})).await;
    let c = post(
        &app,
        "fs/write",
        json!({"epoch":4,"path":"log","content":"saved"}),
    )
    .await;
    let hash = nacho_workspace::cas::hash(b"saved");
    let path = format!("/ws/v2/blob/{hash}");
    let (_, bytes) = call_json(&app, Method::GET, &path, None).await;
    drop(app);
    drop(dir);
    let (_dir, app) = new_test_app();
    let req = Request::put(path).body(Body::from(bytes.as_str().ok_or("blob")?.to_owned()))?;
    assert_eq!(app.clone().oneshot(req).await?.status(), StatusCode::OK);
    let entry = &c["journal"]["commit"]["changes"][0]["entry"];
    let seed = json!({"epoch":5,"seq":0,"entries":{"log":entry}});
    let info = post(&app, "attach", json!({"epoch":5,"seed_manifest":seed})).await;
    assert_ne!(info["boot_id"], first["boot_id"]);
    assert_eq!(info["epoch"], 5);
    assert_eq!(info["head_seq"], 0);
    assert_eq!(
        post(&app, "fs/read", json!({"epoch":5,"path":"log"})).await["content"],
        "saved"
    );
    Ok(())
}

fn seed_remote(dir: &std::path::Path) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    let bare = dir.join("bare.git");
    let seed = dir.join("seed");
    std::fs::create_dir_all(&bare)?;
    std::fs::create_dir_all(&seed)?;
    git(&bare, &["init", "--bare", "--initial-branch=main"])?;
    git(&seed, &["init", "--initial-branch=main"])?;
    std::fs::write(seed.join("README.md"), "hello\n")?;
    std::fs::write(seed.join("other.txt"), "keep\n")?;
    git(&seed, &["add", "."])?;
    git(&seed, &["commit", "-m", "init"])?;
    git(
        &seed,
        &["remote", "add", "origin", bare.to_str().ok_or("path")?],
    )?;
    git(&seed, &["push", "origin", "main"])?;
    Ok(bare)
}

#[tokio::test]
async fn hydrate_repo_and_overlay_attach_preserve_git_without_delta_storm()
-> Result<(), Box<dyn std::error::Error>> {
    let (dir, app) = new_test_app();
    let bare = seed_remote(dir.path())?;
    let res = post(
        &app,
        "hydrate-repo",
        json!({"remote_url": "https://fixture.test/repo.git", "branch": "main"}),
    )
    .await;
    assert_eq!(res["hydrated"], true);
    let info = post(&app, "attach", json!({"epoch": 2, "overlay": true})).await;
    assert_eq!(info["head_seq"], 0);
    assert!(dir.path().join("workspace/.git").is_dir());
    std::fs::write(dir.path().join("workspace/README.md"), "changed\n")?;
    let c = post(
        &app,
        "commit",
        json!({"epoch": 2, "actor": "test", "reason": "exec"}),
    )
    .await;
    assert_eq!(c["head_seq"], 1);
    let changes = c["commit"]["changes"].as_array().ok_or("changes")?;
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["path"], "README.md");
    let root = dir.path().join("workspace");
    git(&root, &["checkout", "-b", "unpublished"])?;
    git(&root, &["commit", "-am", "local"])?;
    git(&root, &["checkout", "main"])?;
    let state = post(&app, "fs/git_export", json!({"epoch":2})).await;
    assert_eq!(state["git_ref"], "refs/heads/main");
    assert!(
        state["bundle"]["size"]
            .as_u64()
            .is_some_and(|n| n > 0 && n <= 8 * 1024 * 1024)
    );
    std::fs::remove_dir_all(root.join(".git"))?;
    git(&root, &["init", "--initial-branch=main"])?;
    git(&root, &["fetch", bare.to_str().ok_or("bare")?, "main"])?;
    git(&root, &["reset", "--hard", "FETCH_HEAD"])?;
    let attached=post(&app,"attach",json!({"epoch":3,"overlay":true,"git":state,
        "deleted_files":["other.txt"],"seed_manifest":{"epoch":3,"seq":1,"entries":{"README.md":changes[0]["entry"]}}})).await;
    assert_eq!(attached["epoch"], 3);
    assert!(!root.join("other.txt").exists());
    assert_eq!(
        std::fs::read_to_string(root.join("README.md"))?,
        "changed\n"
    );
    git(
        &root,
        &["diff", "--quiet", "unpublished", "--", "README.md"],
    )?;
    git(&root, &["show-ref", "--verify", "refs/heads/unpublished"])?;
    Ok(())
}

fn git(cwd: &std::path::Path, args: &[&str]) -> Result<(), Box<dyn std::error::Error>> {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.test")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.test")
        .output()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

#[tokio::test]
async fn existing_repo_imports_bundle_and_applies_patch_once()
-> Result<(), Box<dyn std::error::Error>> {
    use base64::Engine;
    let (dir, app) = new_test_app();
    seed_remote(dir.path())?;
    let seed = dir.path().join("seed");
    post(
        &app,
        "hydrate-repo",
        json!({"remote_url":"https://fixture.test/repo.git","branch":"main"}),
    )
    .await;
    std::fs::write(seed.join("README.md"), "local\n")?;
    git(&seed, &["commit", "-am", "unpushed"])?;
    let bundle = dir.path().join("repo.bundle");
    git(
        &seed,
        &["bundle", "create", bundle.to_str().ok_or("path")?, "HEAD"],
    )?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(std::fs::read(bundle)?);
    let patch = "diff --git a/README.md b/README.md\n--- a/README.md\n+++ b/README.md\n@@ -1 +1 @@\n-local\n+patched\n";
    let req = json!({"bundle_base64":b64,"patch":patch});
    let readme = dir.path().join("workspace/README.md");
    for _ in 0..2 {
        let res = post(&app, "hydrate-repo", req.clone()).await;
        assert_eq!(res["hydrated"], false);
        assert_eq!(std::fs::read_to_string(&readme)?, "patched\n");
    }
    std::fs::write(&readme, "unrelated\n")?;
    let (status, _) = call_json(&app, Method::POST, "/ws/v2/hydrate-repo", Some(req)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(std::fs::read_to_string(readme)?, "unrelated\n");
    Ok(())
}

#[tokio::test]
async fn unborn_head_keeps_tags_and_bundle_bases_reachable()
-> Result<(), Box<dyn std::error::Error>> {
    let (dir, app) = new_test_app();
    seed_remote(dir.path())?;
    let root = dir.path().join("workspace");
    post(
        &app,
        "hydrate-repo",
        json!({"remote_url":"https://fixture.test/repo.git","branch":"main"}),
    )
    .await;
    post(&app, "attach", json!({"epoch":2,"overlay":true})).await;
    git(&root, &["tag", "-am", "local", "local-tag"])?;
    git(&root, &["checkout", "--orphan", "empty"])?;
    let state = post(&app, "fs/git_export", json!({"epoch":2})).await;
    assert_eq!(state["head"], "");
    assert!(state["bundle"]["size"].as_u64().is_some_and(|n| n > 0));
    std::fs::remove_dir_all(root.join(".git"))?;
    git(&root, &["init", "-b", "empty"])?;
    post(
        &app,
        "hydrate-repo",
        json!({"remote_url":"https://fixture.test/repo.git","prerequisites":state["prerequisites"]}),
    )
    .await;
    git(
        &root,
        &[
            "cat-file",
            "-e",
            state["refs"]["refs/heads/main"].as_str().ok_or("main")?,
        ],
    )?;
    assert_no_pins(&root)?;
    post(
        &app,
        "attach",
        json!({"epoch":3,"overlay":true,"git":state}),
    )
    .await;
    git(&root, &["cat-file", "-e", "local-tag^{tag}"])?;
    assert!(!root.join(".git/refs/heads/empty").exists());
    assert!(
        !root.join(".git/refs/nacho/handoff").exists()
            || std::fs::read_dir(root.join(".git/refs/nacho/handoff"))?
                .next()
                .is_none()
    );
    Ok(())
}

fn assert_no_pins(root: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    let out = std::process::Command::new("/usr/bin/git")
        .current_dir(root)
        .args(["for-each-ref", "refs/nacho"])
        .output()?;
    assert!(out.status.success());
    assert!(out.stdout.is_empty());
    Ok(())
}

#[tokio::test]
async fn fresh_incremental_bundle_pins_base_and_cleans_after_failed_retry()
-> Result<(), Box<dyn std::error::Error>> {
    use base64::Engine as _;
    let (dir, app) = new_test_app();
    seed_remote(dir.path())?;
    let root = dir.path().join("workspace");
    let seed = dir.path().join("seed");
    let bundle = dir.path().join("repo.bundle");
    std::fs::write(seed.join("new"), "unpushed")?;
    git(&seed, &["add", "new"])?;
    git(&seed, &["commit", "-m", "pending"])?;
    git(
        &seed,
        &[
            "bundle",
            "create",
            bundle.to_str().ok_or("path")?,
            "HEAD",
            "^HEAD~1",
        ],
    )?;
    let mut data = std::fs::read(bundle)?;
    let request = |data: &[u8]| json!({"remote_url":"https://fixture.test/repo.git","bundle_base64":base64::engine::general_purpose::STANDARD.encode(data)});
    assert_eq!(
        post(&app, "hydrate-repo", request(&data)).await["hydrated"],
        true
    );
    assert_eq!(std::fs::read_to_string(root.join("new"))?, "unpushed");
    assert_no_pins(&root)?;
    data.truncate(data.len() - 32);
    let (status, _) = call_json(
        &app,
        Method::POST,
        "/ws/v2/hydrate-repo",
        Some(request(&data)),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_no_pins(&root)
}

#[tokio::test]
async fn owner_batch_preserves_executable_mode() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;
    let (dir, app) = new_test_app();
    post(&app, "attach", json!({"epoch":1})).await;
    post(
        &app,
        "fs/apply_batch",
        json!({"epoch":1,"device":"desktop","files":{"run":"exec true"},"modes":{"run":0o100755}}),
    )
    .await;
    let script = dir.path().join("workspace/run");
    assert_eq!(script.metadata()?.permissions().mode() & 0o777, 0o755);
    Ok(())
}

#[tokio::test]
async fn reject_git_option_and_refspec_sources() {
    let (_dir, app) = new_test_app();
    for invalid in [
        json!({"branch":"--orphan"}),
        json!({"branch":"main:target"}),
        json!({"commit":"--help"}),
        json!({"remote_url":"--upload-pack=x"}),
    ] {
        let (status, _) = call_json(&app, Method::POST, "/ws/v2/hydrate-repo", Some(invalid)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}
