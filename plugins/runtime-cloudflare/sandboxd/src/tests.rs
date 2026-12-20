use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::router;
use crate::state::AppState;

async fn call_json(app: &axum::Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req_body = match body {
        Some(v) => Body::from(v.to_string()),
        None => Body::empty(),
    };
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(req_body)
        .unwrap_or_else(|_| unreachable!());
    let resp = app.clone().oneshot(req).await.unwrap_or_else(|_| unreachable!());
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let parsed = serde_json::from_slice(&bytes).unwrap_or(Value::String(
        String::from_utf8_lossy(&bytes).into_owned(),
    ));
    (status, parsed)
}

fn new_test_app() -> (tempfile::TempDir, axum::Router) {
    let dir = tempfile::tempdir().unwrap_or_else(|_| unreachable!());
    let ws = dir.path().join("workspace");
    let cargo_home = dir.path().join("cargo");
    let persist_dir = dir.path().join("persist");
    let tmp_dir = dir.path().join("tmp");
    std::fs::create_dir_all(&ws).unwrap_or_else(|_| unreachable!());
    std::fs::create_dir_all(&cargo_home).unwrap_or_else(|_| unreachable!());
    std::fs::create_dir_all(&persist_dir).unwrap_or_else(|_| unreachable!());
    std::fs::create_dir_all(&tmp_dir).unwrap_or_else(|_| unreachable!());
    let app = router(AppState::new(ws, cargo_home, persist_dir, tmp_dir));
    (dir, app)
}

#[tokio::test]
async fn hydrates_execs_streams_and_reports_changes() {
    let (_dir, app) = new_test_app();
    let (status, health) = call_json(&app, Method::GET, "/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["hydrated"], json!(false));

    let (status, hydrated) = call_json(
        &app,
        Method::POST,
        "/hydrate",
        Some(json!({
            "files": {
                "Cargo.toml": "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
                "src/lib.rs": "pub fn add(a: i32, b: i32) -> i32 { a + b }\n#[test]\nfn works() { assert_eq!(add(2, 3), 5); }\n"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(hydrated["hydrated"], json!(true));
    assert_eq!(hydrated["files_written"], json!(2));

    let (status, exec_res) = call_json(
        &app,
        Method::POST,
        "/exec",
        Some(json!({
            "command": "echo 'pub fn mul(a: i32, b: i32) -> i32 { a * b }' >> src/lib.rs && cargo test --offline"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(exec_res["exit_code"], json!(0), "stderr: {}", exec_res["stderr"]);
    assert!(exec_res["stdout"].as_str().unwrap_or_default().contains("test works ... ok"));
    assert!(exec_res["file_changes"]["src/lib.rs"].as_str().unwrap_or_default().contains("pub fn mul"));

    let (status, changes) = call_json(&app, Method::GET, "/changes", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(changes["source"], json!("container_git"));
    assert_eq!(changes["status"]["files"][0]["path"], json!("src/lib.rs"));

    let (status, stream_val) = call_json(
        &app,
        Method::POST,
        "/exec/stream",
        Some(json!({ "command": "echo streamed-ok" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let raw = stream_val.as_str().unwrap_or_default();
    assert!(raw.contains("streamed-ok"));
    assert!(raw.contains("\"type\":\"done\""));
}

#[tokio::test]
async fn deleting_synced_untracked_file_reports_deletion() {
    let (_dir, app) = new_test_app();
    let _ = call_json(
        &app,
        Method::POST,
        "/hydrate",
        Some(json!({ "files": { "seed.txt": "seed\n" } })),
    )
    .await;
    let (status, created) = call_json(
        &app,
        Method::POST,
        "/exec",
        Some(json!({ "command": "printf 'temp\\n' > temp.txt" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(created["file_changes"]["temp.txt"].is_string(), "{created}");
    let (status, removed) = call_json(
        &app,
        Method::POST,
        "/exec",
        Some(json!({ "command": "rm temp.txt" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let deleted: Vec<&str> = removed["deleted_files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    assert!(deleted.contains(&"temp.txt"), "{removed}");
}

#[tokio::test]
async fn deleting_file_synced_from_host_reports_deletion() {
    let (_dir, app) = new_test_app();
    let _ = call_json(
        &app,
        Method::POST,
        "/hydrate",
        Some(json!({ "files": { "seed.txt": "seed\n" } })),
    )
    .await;
    let (status, synced) = call_json(
        &app,
        Method::POST,
        "/sync",
        Some(json!({ "files": { "host.txt": "host\n" }, "deleted_files": [] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(synced["files_written"], json!(1));
    let (status, removed) = call_json(
        &app,
        Method::POST,
        "/exec",
        Some(json!({ "command": "rm host.txt" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let deleted: Vec<&str> = removed["deleted_files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    assert!(deleted.contains(&"host.txt"), "{removed}");
}

#[tokio::test]
async fn hydrate_clone_keeps_recent_history() {
    if !git_available() {
        return;
    }
    let (dir, app) = new_test_app();
    let repo = dir.path().join("source");
    std::fs::create_dir_all(&repo).unwrap_or_else(|_| unreachable!());
    run_git(&repo, &["init", "-q", "-b", "main"]);
    for index in 0..3 {
        std::fs::write(repo.join("file.txt"), format!("{index}\n"))
            .unwrap_or_else(|_| unreachable!());
        run_git(&repo, &["add", "-A"]);
        let message = format!("commit {index}");
        run_git(&repo, &["commit", "-q", "-m", &message]);
    }
    let url = format!("file://{}", repo.display());
    let (status, res) = call_json(
        &app,
        Method::POST,
        "/hydrate",
        Some(json!({
            "remote_url": url,
            "branch": "main",
            "files": {},
            "deleted_files": []
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    let workspace = dir.path().join("workspace");
    let count = run_git(&workspace, &["rev-list", "--count", "HEAD"]);
    assert_eq!(count, "3");
}

#[tokio::test]
async fn sync_skips_unchanged_files() {
    let (_dir, app) = new_test_app();
    let manifest = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let _ = call_json(
        &app,
        Method::POST,
        "/hydrate",
        Some(json!({ "files": { "Cargo.toml": manifest } })),
    )
    .await;
    let (status, sync_res) = call_json(
        &app,
        Method::POST,
        "/sync",
        Some(json!({ "files": { "Cargo.toml": manifest }, "deleted_files": [] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(sync_res["files_written"], json!(0));
}

#[tokio::test]
async fn failed_remote_hydrate_without_files_does_not_mark_hydrated() {
    let (_dir, app) = new_test_app();

    let (status, res) = call_json(
        &app,
        Method::POST,
        "/hydrate",
        Some(json!({
            "remote_url": "file:///definitely-does-not-exist-repo",
            "files": {},
            "deleted_files": []
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(res["ok"], json!(false));
    assert_eq!(res["hydrated"], json!(false));

    let (status, health) = call_json(&app, Method::GET, "/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["hydrated"], json!(false));
}

#[tokio::test]
async fn storage_export_and_import_roundtrips_persist_scope() {
    let (dir, app) = new_test_app();
    let (empty_status, _) = call_json(&app, Method::GET, "/storage/export?scope=persist", None).await;
    assert_eq!(empty_status, StatusCode::NO_CONTENT);

    let (bad_status, _) = call_json(&app, Method::GET, "/storage/export?scope=unknown", None).await;
    assert_eq!(bad_status, StatusCode::BAD_REQUEST);

    let persist_file = dir.path().join("persist").join("notes.txt");
    std::fs::write(&persist_file, "survives-sleep-via-r2").unwrap_or_else(|_| unreachable!());

    let export_req = Request::builder()
        .method(Method::GET)
        .uri("/storage/export?scope=persist")
        .body(Body::empty())
        .unwrap_or_else(|_| unreachable!());
    let export_resp = app
        .clone()
        .oneshot(export_req)
        .await
        .unwrap_or_else(|_| unreachable!());
    assert_eq!(export_resp.status(), StatusCode::OK);
    assert!(export_resp.headers().contains_key("content-length"));
    let archive = to_bytes(export_resp.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap_or_default();
    assert!(!archive.is_empty());

    let (dir2, app2) = new_test_app();
    let import_req = Request::builder()
        .method(Method::POST)
        .uri("/storage/import?scope=persist")
        .header("content-type", "application/zstd")
        .body(Body::from(archive))
        .unwrap_or_else(|_| unreachable!());
    let import_resp = app2
        .clone()
        .oneshot(import_req)
        .await
        .unwrap_or_else(|_| unreachable!());
    assert_eq!(import_resp.status(), StatusCode::OK);
    let restored = std::fs::read_to_string(dir2.path().join("persist").join("notes.txt"))
        .unwrap_or_default();
    assert_eq!(restored, "survives-sleep-via-r2");
}

#[tokio::test]
async fn storage_export_and_import_roundtrips_tmp_scope_without_internal_dirs() {
    let (dir, app) = new_test_app();
    let (empty_status, _) = export_scope_archive(&app, "tmp").await;
    assert_eq!(empty_status, StatusCode::NO_CONTENT);

    let tmp_dir = dir.path().join("tmp");
    for internal in ["nacho-gh", "nacho-git"] {
        let path = tmp_dir.join(internal);
        std::fs::create_dir_all(&path).unwrap_or_else(|_| unreachable!());
        std::fs::write(path.join("state.txt"), "internal").unwrap_or_else(|_| unreachable!());
    }
    let (internal_status, _) = export_scope_archive(&app, "tmp").await;
    assert_eq!(internal_status, StatusCode::NO_CONTENT);

    let work = tmp_dir.join("work");
    std::fs::create_dir_all(&work).unwrap_or_else(|_| unreachable!());
    std::fs::write(work.join("notes.txt"), "survives-sleep-via-r2")
        .unwrap_or_else(|_| unreachable!());
    let (status, archive) = export_scope_archive(&app, "tmp").await;
    assert_eq!(status, StatusCode::OK);
    assert!(!archive.is_empty());

    let (dir2, app2) = new_test_app();
    assert_eq!(
        import_scope_archive(&app2, "tmp", archive.clone()).await,
        StatusCode::OK
    );
    let restored = std::fs::read_to_string(dir2.path().join("tmp/work/notes.txt"))
        .unwrap_or_default();
    assert_eq!(restored, "survives-sleep-via-r2");
    assert!(!dir2.path().join("tmp/nacho-gh").exists());
    assert!(!dir2.path().join("tmp/nacho-git").exists());

    let (dir3, app3) = new_test_app();
    let (other_status, _) = export_scope_archive(&app3, "tmp").await;
    assert_eq!(other_status, StatusCode::NO_CONTENT);
    assert!(!dir3.path().join("tmp/work/notes.txt").exists());
}

async fn export_scope_archive(app: &axum::Router, scope: &str) -> (StatusCode, Vec<u8>) {
    let export_req = Request::builder()
        .method(Method::GET)
        .uri(format!("/storage/export?scope={scope}"))
        .body(Body::empty())
        .unwrap_or_else(|_| unreachable!());
    let export_resp = app
        .clone()
        .oneshot(export_req)
        .await
        .unwrap_or_else(|_| unreachable!());
    let status = export_resp.status();
    let archive = to_bytes(export_resp.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap_or_default();
    (status, archive.to_vec())
}

async fn import_scope_archive(app: &axum::Router, scope: &str, archive: Vec<u8>) -> StatusCode {
    let import_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/storage/import?scope={scope}"))
        .header("content-type", "application/zstd")
        .body(Body::from(archive))
        .unwrap_or_else(|_| unreachable!());
    app.clone()
        .oneshot(import_req)
        .await
        .unwrap_or_else(|_| unreachable!())
        .status()
}

fn git_available() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn run_git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.test")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.test")
        .output()
        .unwrap_or_else(|_| unreachable!());
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn fixture_repo(dir: &std::path::Path) -> (String, String) {
    let repo = dir.join("source");
    std::fs::create_dir_all(&repo).unwrap_or_else(|_| unreachable!());
    run_git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("file.txt"), "main\n").unwrap_or_else(|_| unreachable!());
    run_git(&repo, &["add", "-A"]);
    run_git(&repo, &["commit", "-q", "-m", "main"]);
    let main = run_git(&repo, &["rev-parse", "HEAD"]);
    run_git(&repo, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(repo.join("file.txt"), "feature\n").unwrap_or_else(|_| unreachable!());
    run_git(&repo, &["commit", "-q", "-am", "feature"]);
    let feature = run_git(&repo, &["rev-parse", "HEAD"]);
    run_git(&repo, &["checkout", "-q", "main"]);
    run_git(&repo, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
    (main, feature)
}

#[tokio::test]
async fn boot_id_is_stable_per_process_and_reported_in_health_hydrate_exec() {
    let (dir, app) = new_test_app();
    let state = AppState::new(
        dir.path().join("workspace"),
        dir.path().join("cargo"),
        dir.path().join("persist"),
        dir.path().join("tmp"),
    );
    assert_eq!(state.boot_id.len(), 32);
    let other = AppState::new(
        dir.path().join("workspace2"),
        dir.path().join("cargo2"),
        dir.path().join("persist2"),
        dir.path().join("tmp2"),
    );
    assert_ne!(state.boot_id, other.boot_id);
    let (status, health) = call_json(&app, Method::GET, "/health", None).await;
    assert_eq!(status, StatusCode::OK);
    let boot = health["boot_id"].as_str().unwrap_or_default().to_owned();
    assert_eq!(boot.len(), 32);
    let (_, hydrated) = call_json(
        &app,
        Method::POST,
        "/hydrate",
        Some(json!({"files": {"a.txt": "a"}})),
    )
    .await;
    assert_eq!(hydrated["boot_id"], json!(boot));
    let (_, exec) = call_json(&app, Method::GET, "/health", None).await;
    assert_eq!(exec["boot_id"], json!(boot));
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn hydrate_rejects_failed_required_git_source_with_overlay_and_installs_mediator() {
    let (_dir, app) = new_test_app();
    let (status, failed) = call_json(
        &app,
        Method::POST,
        "/hydrate",
        Some(json!({
            "remote_url": "file:///definitely-does-not-exist-repo",
            "files": {"a.txt": "overlay"},
            "deleted_files": []
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(failed["ok"], json!(false));
    assert_eq!(failed["hydrated"], json!(false));
    let (_, health) = call_json(&app, Method::GET, "/health", None).await;
    assert_eq!(health["hydrated"], json!(false));

    let version = "sandboxd-test-helper";
    let capability = format!("ngit1_{}", "a".repeat(64));
    let helper_dir = std::path::Path::new("/tmp/nacho-git").join(version);
    let git_env = json!({
        "NACHO_GIT_CAPABILITY": capability,
        "NACHO_GIT_HELPER_PATH": helper_dir.join("git_access.py").to_string_lossy(),
        "GIT_CONFIG_SYSTEM": helper_dir.join("gitconfig").to_string_lossy(),
        "GIT_ASKPASS": "bad",
        "GIT_CONFIG_COUNT": "2",
        "GIT_CONFIG_KEY_0": "user.name",
        "GIT_CONFIG_VALUE_0": "Octo Cat",
        "GIT_CONFIG_KEY_1": "user.email",
        "GIT_CONFIG_VALUE_1": "octocat@example.com"
    });
    let (status, hydrated) = call_json(
        &app,
        Method::POST,
        "/hydrate",
        Some(json!({
            "files": {"b.txt": "b"},
            "env": git_env,
            "helper": {"version": version, "source": "print('ok')\n"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(hydrated["hydrated"], json!(true));
    assert!(std::path::Path::new("/tmp/nacho-git")
        .join(version)
        .join("git_access.py")
        .exists());
    assert!(std::path::Path::new("/tmp/nacho-git")
        .join(version)
        .join("hooks")
        .join("pre-push")
        .exists());
    let gitconfig = std::fs::read_to_string(helper_dir.join("gitconfig")).unwrap_or_default();
    assert!(gitconfig.contains("autoSetupRemote = true"), "{gitconfig}");
    assert!(gitconfig.contains("defaultBranch = main"), "{gitconfig}");
    assert!(gitconfig.contains("Octo Cat"), "{gitconfig}");
    let globalconfig = std::fs::read_to_string(helper_dir.join("globalconfig")).unwrap_or_default();
    assert!(globalconfig.contains("Octo Cat"), "{globalconfig}");
    assert!(globalconfig.contains("octocat@example.com"), "{globalconfig}");
    assert!(helper_dir.join("bin").join("git").exists());
    let (_, exec) = call_json(
        &app,
        Method::POST,
        "/exec",
        Some(json!({
            "command": "printf '%s|%s' \"$NACHO_GIT_CAPABILITY\" \"$GIT_ASKPASS\"",
            "env": git_env,
            "helper": {"version": version, "source": "print('ok')\n"}
        })),
    )
    .await;
    assert_eq!(exec["exit_code"], json!(0));
    assert_eq!(exec["stdout"], json!(format!("{}|", capability)));
    let (_, config_exec) = call_json(
        &app,
        Method::POST,
        "/exec",
        Some(json!({
            "command": "git config --global user.name && git config --system --get init.defaultBranch && git config --global --list",
            "env": git_env,
            "helper": {"version": version, "source": "print('ok')\n"}
        })),
    )
    .await;
    assert_eq!(config_exec["exit_code"], json!(0));
    let stdout = config_exec["stdout"].as_str().unwrap_or_default();
    assert!(stdout.contains("Octo Cat"), "{stdout}");
    assert!(stdout.contains("main"), "{stdout}");
    let (status, _) = call_json(
        &app,
        Method::POST,
        "/exec",
        Some(json!({"command": "true", "env": {"bad-key": "x"}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn hydrate_clone_restores_branch_fetches_pinned_commit_and_rejects_bad_checkout() {
    if !git_available() {
        return;
    }
    let (dir, app) = new_test_app();
    let (main, _feature) = fixture_repo(dir.path());
    let source = dir.path().join("source");
    let source_url = source.to_string_lossy().into_owned();
    let (status, res) = call_json(
        &app,
        Method::POST,
        "/hydrate",
        Some(json!({
            "remote_url": source_url,
            "branch": "main",
            "commit": main,
            "files": {},
            "deleted_files": []
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    assert_eq!(res["hydrated"], json!(true));
    let workspace = dir.path().join("workspace");
    let head = run_git(&workspace, &["rev-parse", "HEAD"]);
    assert_eq!(head, main);
    let branch = run_git(&workspace, &["rev-parse", "--abbrev-ref", "HEAD"]);
    assert_eq!(branch, "main");

    let (dir2, app2) = new_test_app();
    let (main2, feature2) = fixture_repo(dir2.path());
    assert_eq!(main2.len(), 40);
    let source2 = dir2.path().join("source").to_string_lossy().into_owned();
    let (status, res) = call_json(
        &app2,
        Method::POST,
        "/hydrate",
        Some(json!({
            "remote_url": source2,
            "branch": "main",
            "commit": feature2,
            "files": {},
            "deleted_files": []
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{res}");
    let workspace2 = dir2.path().join("workspace");
    assert_eq!(run_git(&workspace2, &["rev-parse", "HEAD"]), feature2);
    assert_eq!(
        run_git(&workspace2, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "main"
    );
    assert_eq!(
        run_git(&workspace2, &["config", "--get", "remote.origin.url"]),
        source2
    );

    let (dir3, app3) = new_test_app();
    let (_main3, _feature3) = fixture_repo(dir3.path());
    let source3 = dir3.path().join("source").to_string_lossy().into_owned();
    let (status, res) = call_json(
        &app3,
        Method::POST,
        "/hydrate",
        Some(json!({
            "remote_url": source3,
            "branch": "missing-branch",
            "files": {},
            "deleted_files": []
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{res}");
    assert_eq!(res["hydrated"], json!(false));

    let (dir4, app4) = new_test_app();
    let (_main4, _feature4) = fixture_repo(dir4.path());
    let source4 = dir4.path().join("source").to_string_lossy().into_owned();
    let (status, res) = call_json(
        &app4,
        Method::POST,
        "/hydrate",
        Some(json!({
            "remote_url": source4,
            "commit": "ffffffffffffffffffffffffffffffffffffffff",
            "files": {"overlay.txt": "kept-out"},
            "deleted_files": []
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{res}");
    assert_eq!(res["ok"], json!(false));
}

#[tokio::test]
async fn local_repo_identity_and_hooks_survive_cloud_git_helper() {
    let (_dir, app) = new_test_app();
    let version = "identity-hooks-test";
    let capability = format!("ngit1_{}", "b".repeat(64));
    let helper_dir = std::path::Path::new("/tmp/nacho-git").join(version);
    let git_env = json!({
        "NACHO_GIT_CAPABILITY": capability,
        "NACHO_GIT_HELPER_PATH": helper_dir.join("git_access.py").to_string_lossy(),
        "NACHO_GIT_PROXY_BASE": "https://worker.example/git/v1/do",
        "GIT_CONFIG_SYSTEM": helper_dir.join("gitconfig").to_string_lossy(),
        "NACHO_GIT_USER_NAME": "Cloud User",
        "NACHO_GIT_USER_EMAIL": "cloud@example.com"
    });
    let helper = json!({"version": version, "source": "print('ok')\n"});
    let (status, hydrated) = call_json(
        &app,
        Method::POST,
        "/hydrate",
        Some(json!({"files": {}, "env": git_env, "helper": helper})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{hydrated}");
    let command = r#"set -e
git init -q -b main
git config user.name LocalName
git config user.email local@example.com
echo one > a.txt
git add a.txt
git commit -q -m first
echo "AUTHOR=$(git log -1 --pretty='%an|%ae')"
mkdir -p .git/hooks
printf '#!/bin/sh\necho RAN > .git/hook-ran\n' > .git/hooks/pre-commit
chmod +x .git/hooks/pre-commit
echo two >> a.txt
git add a.txt
git commit -q -m second
test "$(cat .git/hook-ran)" = RAN
git init -q --bare ../origin.git
git remote add origin ../origin.git
printf '#!/bin/sh\necho PREPUSH > .git/prepush-ran\n' > .git/hooks/pre-push
chmod +x .git/hooks/pre-push
git push -q origin main
cat .git/prepush-ran
"#;
    let (status, exec) = call_json(
        &app,
        Method::POST,
        "/exec",
        Some(json!({"command": command, "env": git_env, "helper": helper})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{exec}");
    assert_eq!(exec["exit_code"], json!(0), "stdout: {}\nstderr: {}", exec["stdout"], exec["stderr"]);
    let stdout = exec["stdout"].as_str().unwrap_or_default();
    assert!(stdout.contains("AUTHOR=LocalName|local@example.com"), "{stdout}");
    assert!(stdout.contains("PREPUSH"), "{stdout}");
}

#[tokio::test]
async fn storage_export_and_import_roundtrips_cargo_registry_without_sources() {
    let (dir, app) = new_test_app();
    let registry = dir.path().join("cargo/registry");
    for (path, content) in [
        ("index/index.crates.io/config.json", "{}"),
        ("cache/index.crates.io/demo.crate", "crate-bytes"),
        ("src/index.crates.io/demo/lib.rs", "pub fn demo() {}"),
    ] {
        let target = registry.join(path);
        std::fs::create_dir_all(target.parent().unwrap_or_else(|| unreachable!()))
            .unwrap_or_else(|_| unreachable!());
        std::fs::write(target, content).unwrap_or_else(|_| unreachable!());
    }
    let (status, archive) = export_scope_archive(&app, "cargo").await;
    assert_eq!(status, StatusCode::OK);
    let (dir2, app2) = new_test_app();
    assert_eq!(
        import_scope_archive(&app2, "cargo", archive).await,
        StatusCode::OK
    );
    assert_eq!(
        std::fs::read_to_string(dir2.path().join("cargo/registry/index/index.crates.io/config.json"))
            .unwrap_or_default(),
        "{}"
    );
    assert_eq!(
        std::fs::read_to_string(dir2.path().join("cargo/registry/cache/index.crates.io/demo.crate"))
            .unwrap_or_default(),
        "crate-bytes"
    );
    assert!(!dir2.path().join("cargo/registry/src").exists());
}
