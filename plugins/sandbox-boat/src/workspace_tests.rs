#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;

use base64::Engine as _;
use serde_json::{Value, json};

#[test]
fn export_reads_only_regular_workspace_files_without_syncing() {
    if !python_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("plot.png"), [0xff, 0]).unwrap();
    let read = |name| Command::new("python3")
        .args(["-c", include_str!("workspace.py")])
        .arg(&root)
        .arg("read_bytes")
        .env("NACHO_READ_PATH", name)
        .output().unwrap();
    let result = read("plot.png");
    assert!(result.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&result.stdout).unwrap(),
        json!({"size_bytes": 2, "bytes_base64": "/wA="}));
    assert!(!read("../workspace/plot.png").status.success());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&root, root.join("alias")).unwrap();
        assert!(!read("alias/plot.png").status.success());
    }
}

#[test]
fn multipart_upload_streams_a_large_file_and_retries_the_same_part() {
    if !python_available() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    let path = root.join("video.mp4");
    let file = std::fs::File::create(path).unwrap();
    let size = 500 * 1024 * 1024;
    file.set_len(size).unwrap();
    let script = format!("{}\n{}", include_str!("upload_fixture.py"), include_str!("workspace.py"));
    let upload = json!({
        "url":"https://worker.invalid/attachments/v1/owner", "token":"test",
        "limit":512 * 1024 * 1024, "part_bytes":8 * 1024 * 1024
    });
    let run = || Command::new("python3")
        .args(["-I", "-c", &script]).arg(&root).arg("upload_output")
        .env("NACHO_READ_PATH", "video.mp4").env("NACHO_UPLOAD", upload.to_string())
        .output().unwrap();
    let result = run();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let receipt: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(receipt["size_bytes"], size);
    assert_eq!(receipt["etags"].as_array().unwrap().len(), 63);
    assert_eq!(receipt["etags"][62], "63-4194304");
    assert!(result.stdout.len() < 2048);
    file.set_len(512 * 1024 * 1024 + 1).unwrap();
    assert!(!run().status.success());
}

fn python_available() -> bool {
    Command::new("python3")
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.test")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.test")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn fixture_repo(dir: &Path) -> (PathBuf, String, String) {
    let repo = dir.join("source");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "main\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "main"]);
    let main = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(repo.join("README.md"), "feature\n").unwrap();
    git(&repo, &["commit", "-q", "-am", "feature"]);
    let feature = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["checkout", "-q", "main"]);
    git(&repo, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
    (repo, main, feature)
}

fn bundle_b64(repo: &Path, temp: &Path) -> String {
    let bundle = temp.join("repo.bundle");
    git(repo, &["bundle", "create", bundle.to_str().unwrap(), "main"]);
    base64::engine::general_purpose::STANDARD.encode(std::fs::read(bundle).unwrap())
}

fn digest_hex(text: &str) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(text.as_bytes());
    hex_lower(hasher.finalize())
}

fn run_workspace(
    root: &Path,
    payload: &Value,
    env: &[(&str, &str)],
) -> Result<Value, String> {
    let raw = payload.to_string();
    let operation = digest_hex(&raw);
    let staged = PathBuf::from(format!("/tmp/nacho-{operation}.json"));
    std::fs::write(&staged, &raw).unwrap();
    let script = include_str!("workspace.py");
    let output = Command::new("python3")
        .arg("-c")
        .arg(script)
        .arg(root)
        .arg(&operation)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .envs(env.iter().copied())
        .output()
        .unwrap();
    if !output.status.success() {
        return Err(format!(
            "status {:?}: stderr={} stdout={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&text).map_err(|_| text.into_owned())
}

fn initial_payload(hydration: Value, files: Value) -> Value {
    json!({
        "initial": true,
        "previous": null,
        "hydration": hydration,
        "files": files,
        "deleted": []
    })
}

#[test]
fn workspace_script_bundle_resets_origin_and_keeps_canary_out_of_state() {
    if !python_available() || !git_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (repo, _main, _feature) = fixture_repo(temp.path());
    let bundle = bundle_b64(&repo, temp.path());
    let remote = "https://worker.example.test/git/v1/session/owner/repo.git";
    let canary = "ngit1_canary_secret_do_not_persist";
    let root = temp.path().join("workspace");
    let result = run_workspace(
        &root,
        &initial_payload(
            json!({"bundle_base64": bundle, "branch": "main", "remote_url": remote}),
            json!({"new.txt": "hello"}),
        ),
        &[("NACHO_GIT_CAPABILITY", canary)],
    );
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        git(&root, &["config", "--get", "remote.origin.url"]),
        remote
    );
    assert_eq!(git(&root, &["config", "--get", "user.name"]), "Nacho");
    assert_eq!(git(&root, &["config", "--get", "user.email"]), "nacho@local");
    assert_eq!(
        git(&root, &["config", "--get", "push.autoSetupRemote"]),
        "true"
    );
    assert_eq!(
        git(&root, &["config", "--get", "branch.main.remote"]),
        "origin"
    );
    assert_eq!(
        git(&root, &["config", "--get", "branch.main.merge"]),
        "refs/heads/main"
    );
    let pushurl = Command::new("git")
        .args(["config", "--get", "remote.origin.pushurl"])
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(!pushurl.status.success());
    assert!(root.join("new.txt").exists());
    let baseline = temp.path().join(".nacho-baseline.json");
    let baseline_text = std::fs::read_to_string(baseline).unwrap();
    assert!(!baseline_text.contains(canary));
    for entry in std::fs::read_dir(temp.path()).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            let bytes = std::fs::read(&path).unwrap_or_default();
            assert!(
                !String::from_utf8_lossy(&bytes).contains(canary),
                "canary leaked into {}",
                path.display()
            );
        }
    }
}

#[test]
fn workspace_script_fetches_missing_pinned_commit_and_rejects_bad_targets() {
    if !python_available() || !git_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (repo, _main, feature) = fixture_repo(temp.path());
    let remote = repo.to_string_lossy().into_owned();
    let root = temp.path().join("workspace");
    let result = run_workspace(
        &root,
        &initial_payload(
            json!({"remote_url": remote, "branch": "main", "commit": feature}),
            json!({}),
        ),
        &[("NACHO_GIT_REMOTE_URL", remote.as_str())],
    );
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(git(&root, &["rev-parse", "HEAD"]), feature);
    assert_eq!(
        git(&root, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "main"
    );

    let wrong_temp = tempfile::tempdir().unwrap();
    let (wrong_repo, _, _) = fixture_repo(wrong_temp.path());
    let wrong_remote = wrong_repo.to_string_lossy().into_owned();
    let wrong_root = wrong_temp.path().join("workspace");
    let wrong = run_workspace(
        &wrong_root,
        &initial_payload(
            json!({"remote_url": wrong_remote, "branch": "missing-branch"}),
            json!({}),
        ),
        &[],
    );
    assert!(wrong.is_err());
    assert!(!wrong_root.exists());

    let missing = run_workspace(
        &wrong_temp.path().join("workspace2"),
        &initial_payload(
            json!({"remote_url": wrong_remote, "commit": "f".repeat(40)}),
            json!({"overlay.txt": "kept"}),
        ),
        &[],
    );
    assert!(missing.is_err());
}

#[test]
fn workspace_script_rejects_conflicts_and_symlinks_and_handles_changed_origin() {
    if !python_available() || !git_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (repo, _main, _feature) = fixture_repo(temp.path());
    let remote = repo.to_string_lossy().into_owned();
    let root = temp.path().join("workspace");
    let first = initial_payload(
        json!({"remote_url": remote, "branch": "main"}),
        json!({"a.txt": "one"}),
    );
    let initial = run_workspace(&root, &first, &[]);
    assert!(initial.is_ok(), "{initial:?}");
    let revision = digest_hex(&first.to_string());
    let update = json!({
        "initial": false,
        "previous": revision,
        "hydration": null,
        "files": {"a.txt": "two"},
        "deleted": []
    });
    let applied = run_workspace(&root, &update, &[]);
    assert!(applied.is_ok(), "{applied:?}");
    assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "two");
    let conflict = run_workspace(
        &root,
        &json!({
            "initial": false,
            "previous": revision,
            "hydration": null,
            "files": {"a.txt": "three"},
            "deleted": []
        }),
        &[],
    );
    assert!(conflict.is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/etc/passwd", root.join("link.txt")).unwrap();
        let symlink_update = json!({
            "initial": false,
            "previous": digest_hex(&update.to_string()),
            "hydration": null,
            "files": {"link.txt": "escape"},
            "deleted": []
        });
        assert!(run_workspace(&root, &symlink_update, &[]).is_err());
    }
}


#[test]
fn workspace_script_applies_chunked_updates() {
    if !python_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    let chunk = PathBuf::from(format!("/tmp/nacho-chunk-test-{}.json", std::process::id()));
    std::fs::write(&chunk, r#"{"a.txt":"one","b.txt":"two"}"#).unwrap();
    let payload = json!({
        "initial": true,
        "previous": null,
        "hydration": null,
        "files": {},
        "chunks": [chunk.to_string_lossy()],
        "deleted": []
    });
    let result = run_workspace(&root, &payload, &[]);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "one");
    assert_eq!(std::fs::read_to_string(root.join("b.txt")).unwrap(), "two");
    assert!(!chunk.exists());
}

fn install_helper_scripts(helper: &Path, helper_source: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(helper.join("bin")).unwrap();
    std::fs::create_dir_all(helper.join("hooks")).unwrap();
    for (path, content) in [
        (helper.join("bin").join("git"), crate::hydrate::GIT_WRAPPER),
        (
            helper.join("bin").join("git-remote"),
            crate::hydrate::GIT_REMOTE_WRAPPER,
        ),
        (
            helper.join("hooks").join("pre-push"),
            crate::hydrate::PRE_PUSH_HOOK,
        ),
        (helper.join("git_access.py"), helper_source),
    ] {
        std::fs::write(&path, content).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
}

fn helper_env(helper: &Path, proxy_base: &str) -> Vec<(String, String)> {
    vec![
        (
            "NACHO_GIT_HELPER_PATH".to_owned(),
            helper.join("git_access.py").to_string_lossy().into_owned(),
        ),
        ("NACHO_GIT_PROXY_BASE".to_owned(), proxy_base.to_owned()),
        (
            "NACHO_GIT_CAPABILITY".to_owned(),
            format!("ngit1_{}", "a".repeat(64)),
        ),
        ("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()),
        (
            "GIT_CONFIG_GLOBAL".to_owned(),
            "/dev/null".to_owned(),
        ),
    ]
}

fn run_wrapper_git(
    helper: &Path,
    root: &Path,
    args: &[&str],
    env: &[(String, String)],
) -> std::process::Output {
    let mut command = Command::new(helper.join("bin").join("git"));
    command
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.test")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.test")
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    command.output().unwrap()
}

fn prepare_local_push_fixture(temp: &Path) -> (PathBuf, PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let helper = temp.join("helper");
    let source = r#"import os
import sys
if len(sys.argv) > 1 and sys.argv[1] == "pre-push":
    with open(os.environ["FAKE_INTENT_MARKER"], "w") as handle:
        handle.write(sys.stdin.read())
    sys.exit(int(os.environ.get("FAKE_INTENT_STATUS", "0")))
sys.exit(0)
"#;
    install_helper_scripts(&helper, source);
    let repo = temp.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    git(&repo, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(repo.join("a.txt"), "two\n").unwrap();
    git(&repo, &["commit", "-q", "-am", "second"]);
    let bare = temp.join("origin.git");
    git(temp, &["init", "-q", "--bare", bare.to_str().unwrap()]);
    git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
    std::fs::create_dir_all(repo.join(".git").join("hooks")).unwrap();
    let local_hook = repo.join(".git").join("hooks").join("pre-push");
    std::fs::write(&local_hook, "#!/bin/sh\necho local >> \"$LOCAL_HOOK_MARKER\"\n").unwrap();
    std::fs::set_permissions(&local_hook, std::fs::Permissions::from_mode(0o700)).unwrap();
    (helper, repo, bare)
}

#[test]
fn git_wrapper_chains_local_prepush_runs_intent_and_rewrites_remote() {
    if !python_available() || !git_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (helper, repo, _bare) = prepare_local_push_fixture(temp.path());
    let intent_marker = temp.path().join("intent.txt");
    let local_marker = temp.path().join("local.txt");
    let mut env = helper_env(&helper, "https://worker.example/git/v1/do");
    env.push(("FAKE_INTENT_MARKER".to_owned(), intent_marker.to_string_lossy().into_owned()));
    env.push(("LOCAL_HOOK_MARKER".to_owned(), local_marker.to_string_lossy().into_owned()));
    let output = run_wrapper_git(&helper, &repo, &["push", "-q", "origin", "feature"], &env);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(local_marker.exists());
    let intent = std::fs::read_to_string(&intent_marker).unwrap();
    assert!(intent.contains("refs/heads/feature"), "{intent}");

    let mut deny_env = env.clone();
    deny_env.push(("FAKE_INTENT_STATUS".to_owned(), "1".to_owned()));
    std::fs::write(repo.join("a.txt"), "three\n").unwrap();
    git(&repo, &["commit", "-q", "-am", "third"]);
    let denied = run_wrapper_git(&helper, &repo, &["push", "-q", "origin", "feature"], &deny_env);
    assert!(!denied.status.success());

    git(
        &repo,
        &[
            "remote",
            "set-url",
            "origin",
            "https://worker.example/git/v1/do/owner/repo.git",
        ],
    );
    let remote = run_wrapper_git(&helper, &repo, &["remote", "-v"], &env);
    assert!(remote.status.success());
    let text = String::from_utf8_lossy(&remote.stdout);
    assert!(text.contains("https://github.com/owner/repo.git"), "{text}");
    assert!(!text.contains("worker.example"), "{text}");
}

fn pending_proxy_server() -> (std::process::Child, u16) {
    use std::io::{BufRead, BufReader};
    let script = r##"import http.server, json, sys
def packet(data):
    return ("%04x" % (len(data) + 4)).encode() + data
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        service = packet(b"# service=git-receive-pack\n")
        advert = packet(b"0000000000000000000000000000000000000000 capabilities^{}\x00report-status delete-refs side-band-64k ofs-delta\n")
        body = service + b"0000" + advert + b"0000"
        self.send_response(200)
        self.send_header("content-type", "application/x-git-receive-pack-advertisement")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def do_POST(self):
        length = int(self.headers.get("content-length", "0"))
        self.rfile.read(length)
        body = json.dumps({"status": "pending", "message": "Cloud GitHub push approval is required."}).encode()
        self.send_response(202)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *args):
        pass
server = http.server.HTTPServer(("127.0.0.1", 0), Handler)
print(server.server_port, flush=True)
while True:
    server.handle_request()
"##;
    let mut child = Command::new("python3")
        .args(["-c", script])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut line = String::new();
    BufReader::new(stdout).read_line(&mut line).unwrap();
    let port = line.trim().parse().unwrap();
    (child, port)
}

#[test]
fn git_wrapper_surfaces_pending_cloud_push_approval_from_real_helper() {
    if !python_available() || !git_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let helper = temp.path().join("helper");
    let source = include_str!("../../github/sandbox/git_access.py");
    install_helper_scripts(&helper, source);
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    let (mut server, port) = pending_proxy_server();
    let proxy = format!("http://127.0.0.1:{port}/git/v1/do");
    git(&repo, &["remote", "add", "origin", &format!("{proxy}/owner/repo.git")]);
    let env = helper_env(&helper, &proxy);
    let output = run_wrapper_git(&helper, &repo, &["push", "-q", "origin", "main"], &env);
    let _ = server.kill();
    let _ = server.wait();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("approval is required"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn bootstrap_bundle_executes_atomically_with_expected_modes() {
    use std::os::unix::fs::PermissionsExt;
    if !python_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bin = root.join("bin");
    let cfg = root.join("config");
    let exe_path = bin.join("tool");
    let secret_path = cfg.join("config.yml");
    let bundle = crate::bootstrap::BootstrapBundle {
        dirs: vec![
            (root.display().to_string(), 0o700),
            (bin.display().to_string(), 0o700),
            (cfg.display().to_string(), 0o700),
        ],
        files: vec![
            crate::bootstrap::BootstrapFile {
                path: exe_path.display().to_string(),
                mode: 0o700,
                content: "#!/bin/sh\necho 'quoted $HOME \"ok\"'\n".to_owned(),
            },
            crate::bootstrap::BootstrapFile {
                path: secret_path.display().to_string(),
                mode: 0o600,
                content: "version: \"1\"\n".to_owned(),
            },
        ],
    };
    let command = crate::bootstrap::build_command(&bundle).unwrap();
    let out = Command::new("sh").args(["-c", &command]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        std::fs::read_to_string(&exe_path).unwrap(),
        "#!/bin/sh\necho 'quoted $HOME \"ok\"'\n"
    );
    assert_eq!(std::fs::read_to_string(&secret_path).unwrap(), "version: \"1\"\n");
    assert_eq!(std::fs::metadata(&exe_path).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(std::fs::metadata(&secret_path).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn workspace_script_falls_back_from_missing_branch_clone_with_shutil() {
    if !python_available() || !git_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let (repo, main, _feature) = fixture_repo(temp.path());
    let remote = repo.to_string_lossy().into_owned();
    let root = temp.path().join("workspace");
    let result = run_workspace(
        &root,
        &initial_payload(
            json!({"remote_url": remote, "branch": "local-only-branch", "commit": main}),
            json!({}),
        ),
        &[],
    );
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(git(&root, &["branch", "--show-current"]), "local-only-branch");
    assert_eq!(git(&root, &["rev-parse", "HEAD"]), main);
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
