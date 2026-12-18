use std::error::Error;
use std::fs;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use nacho_contracts::projects::{
    GitPushExactReq, GitPushExactRes, ShellRunReq, ShellRunRes, ShellRunWithLimitsReq,
};
use nacho_kernel::{KernelError, Payload};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdout, Command};
use tokio::time::timeout;

use super::{LocalWorkspacePlugin, terminate_process_group};

static TEMP_ID: AtomicU64 = AtomicU64::new(1);

fn temp_dir(label: &str) -> PathBuf {
    let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "nacho-workspace-{label}-{}-{id}",
        std::process::id()
    ))
}

async fn run_git(dir: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .await?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

const WAIT: Duration = Duration::from_secs(5);

fn spawn_group(script: &str) -> io::Result<Child> {
    Command::new("sh")
        .args(["-c", script])
        .process_group(0)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
}

async fn read_line(output: &mut BufReader<ChildStdout>) -> Result<String, Box<dyn Error>> {
    let mut line = String::new();
    timeout(WAIT, output.read_line(&mut line)).await??;
    Ok(line)
}

async fn assert_group_termination(
    trap: &str,
    expected_signal: libc::c_int,
) -> Result<(), Box<dyn Error>> {
    let mut target = spawn_group(&format!(
        "{trap}; exec 3<&0; (printf 'descendant ready\\n'; IFS= read -r line <&3) & wait"
    ))?;
    let _target_input = target.stdin.take().ok_or("missing target stdin pipe")?;
    let mut target_output =
        BufReader::new(target.stdout.take().ok_or("missing target stdout pipe")?);
    assert_eq!(read_line(&mut target_output).await?, "descendant ready\n");

    let mut bystander = spawn_group("IFS= read -r line && printf '%s\\n' \"$line\"")?;
    let mut bystander_input = bystander
        .stdin
        .take()
        .ok_or("missing bystander stdin pipe")?;
    let mut bystander_output = BufReader::new(
        bystander
            .stdout
            .take()
            .ok_or("missing bystander stdout pipe")?,
    );

    let pid = target.id();
    timeout(WAIT, terminate_process_group(pid, &mut target)).await?;
    assert_eq!(target.wait().await?.signal(), Some(expected_signal));
    assert_eq!(
        read_line(&mut target_output).await?,
        "",
        "descendant still holds stdout open"
    );

    bystander_input.write_all(b"still running\n").await?;
    assert_eq!(read_line(&mut bystander_output).await?, "still running\n");
    assert!(timeout(WAIT, bystander.wait()).await??.success());
    Ok(())
}

#[tokio::test]
async fn termination_signals_only_the_target_process_group() -> Result<(), Box<dyn Error>> {
    assert_group_termination("trap - TERM", libc::SIGTERM).await
}

#[tokio::test]
async fn termination_escalates_when_the_process_group_ignores_term() -> Result<(), Box<dyn Error>> {
    assert_group_termination("trap '' TERM", libc::SIGKILL).await
}

#[tokio::test]
async fn shell_preserves_stdin_environment_and_output_limits() -> Result<(), Box<dyn Error>> {
    let plugin = LocalWorkspacePlugin::new();
    let dir = temp_dir("shell");
    fs::create_dir_all(&dir)?;
    let request = ShellRunWithLimitsReq {
        run: ShellRunReq {
            cwd: dir.display().to_string(),
            command: "IFS= read -r line; printf '%s:%s' \"$line\" \"${HOME:-unset}\"".to_owned(),
            timeout_ms: Some(5_000),
            session_id: Some("s1".to_owned()),
            stdin: Some("hello\n".to_owned()),
        },
        max_stdout_bytes: Some(1024),
    };
    let payload = plugin
        .dispatch_shell("run", Payload::json(&request)?)
        .await?;
    let res: ShellRunRes = payload.parse_json()?;
    assert_eq!(res.exit_code, 0, "{res:?}");
    assert!(res.stdout.starts_with("hello:"), "{res:?}");
    assert!(!res.stdout.ends_with("unset"), "{res:?}");

    let limited = ShellRunWithLimitsReq {
        run: ShellRunReq {
            cwd: dir.display().to_string(),
            command: "printf 'abcdefghij'".to_owned(),
            timeout_ms: Some(5_000),
            session_id: None,
            stdin: None,
        },
        max_stdout_bytes: Some(4),
    };
    let payload = plugin
        .dispatch_shell("run", Payload::json(&limited)?)
        .await?;
    let res: ShellRunRes = payload.parse_json()?;
    assert!(res.stdout.starts_with("abcd"), "{res:?}");
    assert!(res.stdout.contains("truncated"), "{res:?}");
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

async fn prepare_push_repo(
    base: &Path,
) -> Result<(PathBuf, PathBuf, String, String), Box<dyn Error>> {
    let local = base.join("repo");
    let remote = base.join("remote.git");
    fs::create_dir_all(&local)?;
    let output = Command::new("git")
        .args(["init", "--bare", "-q"])
        .arg(&remote)
        .output()
        .await?;
    assert!(output.status.success());
    run_git(&local, &["init", "-q"]).await?;
    run_git(&local, &["config", "user.email", "push@example.test"]).await?;
    run_git(&local, &["config", "user.name", "Push Test"]).await?;
    fs::write(local.join("file.txt"), "hello\n")?;
    run_git(&local, &["add", "file.txt"]).await?;
    run_git(&local, &["commit", "-qm", "initial"]).await?;
    let branch = run_git(&local, &["branch", "--show-current"]).await?;
    let head = run_git(&local, &["rev-parse", "HEAD"]).await?;
    run_git(
        &local,
        &["remote", "add", "origin", remote.to_string_lossy().as_ref()],
    )
    .await?;
    Ok((local, remote, branch, head))
}

async fn push_exact(
    plugin: &LocalWorkspacePlugin,
    req: GitPushExactReq,
) -> Result<GitPushExactRes, KernelError> {
    let payload = plugin
        .dispatch_git("push_exact", Payload::json(&req)?)
        .await?;
    payload.parse_json()
}

fn push_request(
    local: &Path,
    remote_url: &str,
    branch: &str,
    source: &str,
    expected: Option<&str>,
) -> GitPushExactReq {
    GitPushExactReq {
        root: local.to_string_lossy().into_owned(),
        remote: "origin".to_owned(),
        remote_url: remote_url.to_owned(),
        source_oid: source.to_owned(),
        refspec: format!("{source}:refs/heads/{branch}"),
        expected_old_oid: expected.map(str::to_owned),
        timeout_ms: Some(15_000),
    }
}

async fn commit_file(local: &Path, content: &str, message: &str) -> Result<String, Box<dyn Error>> {
    fs::write(local.join("file.txt"), content)?;
    run_git(local, &["add", "file.txt"]).await?;
    run_git(local, &["commit", "-qm", message]).await?;
    run_git(local, &["rev-parse", "HEAD"]).await
}

async fn remote_head(remote: &Path, branch: &str) -> Result<String, Box<dyn Error>> {
    run_git(remote, &["rev-parse", &format!("refs/heads/{branch}")]).await
}

#[tokio::test]
async fn git_push_exact_pushes_exact_commit_with_lease() -> Result<(), Box<dyn Error>> {
    let plugin = LocalWorkspacePlugin::new();
    let base = temp_dir("push-exact");
    let (local, remote, branch, first) = prepare_push_repo(&base).await?;
    let remote_url = remote.to_string_lossy().into_owned();
    let res = push_exact(
        &plugin,
        push_request(&local, &remote_url, &branch, &first, None),
    )
    .await?;
    assert_eq!(res.exit_code, 0, "{res:?}");
    assert_eq!(remote_head(&remote, &branch).await?, first);

    let second = commit_file(&local, "second\n", "second").await?;
    let res = push_exact(
        &plugin,
        push_request(&local, &remote_url, &branch, &second, Some(&first)),
    )
    .await?;
    assert_eq!(res.exit_code, 0, "{res:?}");
    assert_eq!(remote_head(&remote, &branch).await?, second);

    let third = commit_file(&local, "third\n", "third").await?;
    let res = push_exact(
        &plugin,
        push_request(&local, &remote_url, &branch, &third, Some(&first)),
    )
    .await?;
    assert_ne!(res.exit_code, 0, "{res:?}");
    assert_eq!(remote_head(&remote, &branch).await?, second);

    let missing = push_request(
        &local,
        &remote_url,
        &branch,
        "ffffffffffffffffffffffffffffffffffffffff",
        None,
    );
    let err = push_exact(&plugin, missing).await.unwrap_err();
    assert!(
        matches!(err, KernelError::Plugin { ref code, .. } if code == "push_commit_missing"),
        "{err:?}"
    );
    let _ = fs::remove_dir_all(&base);
    Ok(())
}

#[tokio::test]
async fn git_push_exact_rejects_rewritten_or_pushurl_mismatch() -> Result<(), Box<dyn Error>> {
    let plugin = LocalWorkspacePlugin::new();
    let base = temp_dir("push-rewrite");
    let local = base.join("repo");
    fs::create_dir_all(&local)?;
    run_git(&local, &["init", "-q"]).await?;
    run_git(
        &local,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/octocat/demo.git",
        ],
    )
    .await?;
    let oid = "1111111111111111111111111111111111111111".to_owned();
    let request = push_request(
        &local,
        "https://github.com/octocat/demo.git",
        "main",
        &oid,
        None,
    );
    run_git(
        &local,
        &[
            "config",
            "url.https://evil.example/.insteadOf",
            "https://github.com/",
        ],
    )
    .await?;
    let err = push_exact(&plugin, request.clone()).await.unwrap_err();
    assert!(
        matches!(err, KernelError::Plugin { ref code, .. } if code == "push_remote_mismatch"),
        "{err:?}"
    );
    run_git(
        &local,
        &["config", "--unset", "url.https://evil.example/.insteadOf"],
    )
    .await?;
    run_git(
        &local,
        &[
            "config",
            "remote.origin.pushurl",
            "https://evil.example/octocat/demo.git",
        ],
    )
    .await?;
    let err = push_exact(&plugin, request).await.unwrap_err();
    assert!(
        matches!(err, KernelError::Plugin { ref code, .. } if code == "push_remote_mismatch"),
        "{err:?}"
    );
    let _ = fs::remove_dir_all(&base);
    Ok(())
}
