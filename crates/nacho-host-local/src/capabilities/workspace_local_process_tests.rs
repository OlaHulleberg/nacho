use std::error::Error;
use std::fs;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use nacho_contracts::projects::{
    AgentShellPolicy, BlockedShellProgram, ShellRunReq, ShellRunRes, ShellRunWithLimitsReq,
};
use nacho_kernel::Payload;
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

async fn run_shell(
    plugin: &LocalWorkspacePlugin,
    session: Option<&str>,
    cwd: &Path,
    command: &str,
) -> Result<ShellRunRes, Box<dyn Error>> {
    let request = ShellRunWithLimitsReq {
        run: ShellRunReq {
            cwd: cwd.display().to_string(),
            command: command.to_owned(),
            timeout_ms: Some(5_000),
            session_id: session.map(str::to_owned),
            stdin: None,
        },
        max_stdout_bytes: Some(8 * 1024),
    };
    let payload = plugin
        .dispatch_shell("run", Payload::json(&request)?)
        .await?;
    Ok(payload.parse_json()?)
}

async fn run_git(dir: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
    let output = Command::new("git").args(args).current_dir(dir).output().await?;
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
async fn shell_policy_applies_only_to_agent_sessions_and_isolates_env()
-> Result<(), Box<dyn Error>> {
    let plugin = LocalWorkspacePlugin::new();
    let dir = temp_dir("policy");
    fs::create_dir_all(&dir)?;
    let policy = AgentShellPolicy {
        plugin_id: "test.policy".to_owned(),
        env_remove: vec!["NACHO_SHELL_POLICY_TEST".to_owned()],
        isolated_env_dirs: vec!["NACHO_SHELL_POLICY_DIR".to_owned()],
        blocked_programs: vec![BlockedShellProgram {
            program: "sh".to_owned(),
            allow_first_args: vec!["-c".to_owned()],
            blocked_subcommands: Vec::new(),
            target_hosts: Vec::new(),
            message: "blocked by test policy".to_owned(),
        }],
    };
    plugin.set_shell_policy(policy)?;
    let blocked = run_shell(&plugin, Some("s1"), &dir, "sh /nonexistent").await?;
    assert_eq!(blocked.exit_code, 1);
    assert!(blocked.stderr.contains("blocked by test policy"));
    let trusted = run_shell(&plugin, None, &dir, "sh /nonexistent").await?;
    assert!(!trusted.stderr.contains("blocked by test policy"));
    let isolated = run_shell(
        &plugin,
        Some("s1"),
        &dir,
        "sh -c 'printf %s \"$NACHO_SHELL_POLICY_DIR\"'",
    )
    .await?;
    assert_eq!(isolated.exit_code, 0, "{isolated:?}");
    assert!(
        Path::new(isolated.stdout.trim()).is_dir(),
        "isolated env dir should exist: {isolated:?}"
    );
    let trusted_env = run_shell(
        &plugin,
        None,
        &dir,
        "sh -c 'printf %s \"${NACHO_SHELL_POLICY_DIR:-unset}\"'",
    )
    .await?;
    assert_eq!(trusted_env.stdout, "unset");
    assert!(plugin.clear_shell_policy("test.policy"));
    let cleared = run_shell(&plugin, Some("s1"), &dir, "sh /nonexistent").await?;
    assert!(!cleared.stderr.contains("blocked by test policy"));
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

async fn prepare_policy_repo(base: &Path) -> Result<(PathBuf, String), Box<dyn Error>> {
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
    run_git(&local, &["config", "user.email", "policy@example.test"]).await?;
    run_git(&local, &["config", "user.name", "Policy Test"]).await?;
    fs::write(local.join("file.txt"), "hello\n")?;
    run_git(&local, &["add", "file.txt"]).await?;
    run_git(&local, &["commit", "-qm", "initial"]).await?;
    let branch = run_git(&local, &["branch", "--show-current"]).await?;
    run_git(
        &local,
        &["remote", "add", "origin", remote.to_string_lossy().as_ref()],
    )
    .await?;
    Ok((local, branch))
}

#[tokio::test]
async fn shell_policy_git_push_blocks_only_matching_remote_host() -> Result<(), Box<dyn Error>> {
    let plugin = LocalWorkspacePlugin::new();
    let base = temp_dir("git-policy");
    let (local, branch) = prepare_policy_repo(&base).await?;
    let policy = AgentShellPolicy {
        plugin_id: "test.policy".to_owned(),
        env_remove: Vec::new(),
        isolated_env_dirs: Vec::new(),
        blocked_programs: vec![BlockedShellProgram {
            program: "git".to_owned(),
            allow_first_args: Vec::new(),
            blocked_subcommands: vec!["push".to_owned()],
            target_hosts: vec!["github.com".to_owned()],
            message: "github push blocked by test policy".to_owned(),
        }],
    };
    plugin.set_shell_policy(policy)?;
    let push_local = run_shell(
        &plugin,
        Some("s1"),
        &base,
        &format!("git -C {} push origin {branch}", local.display()),
    )
    .await?;
    assert_eq!(push_local.exit_code, 0, "{push_local:?}");
    let commit_message_push = run_shell(
        &plugin,
        Some("s1"),
        &base,
        &format!("git -C {} commit --allow-empty -m push", local.display()),
    )
    .await?;
    assert_eq!(commit_message_push.exit_code, 0, "{commit_message_push:?}");
    run_git(
        &local,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/example/repo.git",
        ],
    )
    .await?;
    let blocked = run_shell(
        &plugin,
        Some("s1"),
        &base,
        &format!("git -C {} push origin {branch}", local.display()),
    )
    .await?;
    assert_eq!(blocked.exit_code, 1, "{blocked:?}");
    assert!(blocked.stderr.contains("github push blocked by test policy"));
    let _ = fs::remove_dir_all(&base);
    Ok(())
}
