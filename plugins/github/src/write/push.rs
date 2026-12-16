use nacho_contracts::github::GithubConfig;
use nacho_contracts::projects::{GitRefShaReq, ProjectInfo, ShellRunReq, ShellRunRes};
use nacho_contracts::services;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{ExecutedWrite, PreparedWrite, WriteOp, truncate_text, validate_repo, validate_sha};
use crate::client;
use crate::host::{Host, HostError, call_json};
use crate::url;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct PushArgs {
    #[serde(default)]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PushSpec {
    pub root: String,
    pub owner: String,
    pub repo: String,
    pub branch: String,
    pub source_sha: String,
    pub expected_remote_sha: Option<String>,
    pub remote_url: String,
}

#[derive(Clone, Copy)]
struct RepoRef<'a> {
    owner: &'a str,
    repo: &'a str,
}

pub(crate) async fn prepare<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    session_id: &str,
    args: PushArgs,
) -> Result<PreparedWrite, HostError> {
    let (project, branch, remote_url) = resolve_project(host, session_id, args).await?;
    let (host_name, owner, repo) = parse_remote(&remote_url, cfg)?;
    validate_repo(&owner, &repo)?;
    let source_sha = git_ref_sha(host, &project.root_path, &format!("refs/heads/{branch}"))
        .await?
        .ok_or_else(|| {
            HostError::new(
                "branch_not_found",
                format!("Local branch `{branch}` does not exist."),
            )
        })?;
    validate_sha(&source_sha, "local commit")?;
    let target = RepoRef {
        owner: &owner,
        repo: &repo,
    };
    let expected_remote_sha = remote_branch_sha(host, cfg, target, &branch).await?;
    if let Some(expected) = expected_remote_sha.as_deref() {
        validate_sha(expected, "remote commit")?;
        ensure_fast_forward(host, cfg, target, expected, &source_sha).await?;
    }
    let warning = push_capability_warning(host, cfg, target).await?;
    let summary = format!("Push branch {branch} to {owner}/{repo}");
    let detail = format!(
        "{} -> refs/heads/{branch} · {} · Account {}",
        truncate_text(&source_sha, 12),
        remote_state(expected_remote_sha.as_deref()),
        client::account_label(cfg)
    );
    let remote_url = format!("https://{host_name}/{owner}/{repo}.git");
    Ok(PreparedWrite {
        op: WriteOp::PushBranch(PushSpec {
            root: project.root_path,
            owner,
            repo,
            branch,
            source_sha,
            expected_remote_sha,
            remote_url,
        }),
        summary,
        detail,
        warning,
    })
}

fn remote_state(sha: Option<&str>) -> String {
    match sha {
        Some(sha) => format!("expected remote {}", truncate_text(sha, 12)),
        None => "creates new remote branch".to_owned(),
    }
}

async fn resolve_project<H: Host>(
    host: &H,
    session_id: &str,
    args: PushArgs,
) -> Result<(ProjectInfo, String, String), HostError> {
    let project = super::current_session_project(host, session_id)
        .await
        .map_err(push_unavailable)?
        .ok_or_else(|| {
            HostError::new(
                "push_requires_project",
                "Open a workspace project before using github_push.",
            )
        })?;
    let branch = args
        .branch
        .or_else(|| project.git_branch.clone())
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            HostError::new(
                "push_requires_branch",
                "The project has no checked-out branch to push.",
            )
        })?;
    validate_branch(&branch)?;
    let remote_url =
        resolve_remote(host, &project.root_path, project.remote_url.as_deref()).await?;
    Ok((project, branch, remote_url))
}

fn push_unavailable(error: HostError) -> HostError {
    if matches!(
        error.code.as_str(),
        "service_not_found" | "unknown_service" | "unknown_method"
    ) {
        HostError::new(
            "push_unavailable",
            "github_push is only available for local workspace threads. Use github_commit_files and github_create_pr instead.",
        )
    } else {
        error
    }
}

async fn resolve_remote<H: Host>(
    host: &H,
    root: &str,
    project_remote: Option<&str>,
) -> Result<String, HostError> {
    if let Some(remote) = project_remote.filter(|value| !value.trim().is_empty()) {
        return Ok(remote.to_owned());
    }
    let req = json!({ "root": root });
    let url: Option<String> = call_json(host, services::GIT_LOCAL, "origin_url", &req).await?;
    url.filter(|value| !value.trim().is_empty()).ok_or_else(|| {
        HostError::new(
            "push_requires_remote",
            "The project has no Git origin remote.",
        )
    })
}

fn parse_remote(raw: &str, cfg: &GithubConfig) -> Result<(String, String, String), HostError> {
    let trimmed = raw.trim();
    let (host, path) = if let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
    {
        let (authority, path) = rest.split_once('/').ok_or_else(invalid_remote)?;
        let host = authority
            .split('@')
            .next_back()
            .unwrap_or_default()
            .split(':')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        (host, path)
    } else if let Some((left, right)) = trimmed.split_once(':') {
        let host = left
            .rsplit('@')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        (host, right)
    } else {
        return Err(invalid_remote());
    };
    let expected_api_host = client::extract_url_host(client::api_base(cfg)).unwrap_or_default();
    if host != "github.com" && host != expected_api_host {
        return Err(invalid_remote());
    }
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, repo) = path.split_once('/').ok_or_else(invalid_remote)?;
    if repo.contains('/') {
        return Err(invalid_remote());
    }
    Ok((host, owner.to_owned(), repo.to_owned()))
}

fn invalid_remote() -> HostError {
    HostError::new(
        "push_requires_github_remote",
        "The project origin is not a supported GitHub repository remote.",
    )
}

fn validate_branch(branch: &str) -> Result<(), HostError> {
    url::validate_ref_name("branch", branch)?;
    let bad = branch == "@"
        || branch.contains("..")
        || branch.contains("@{")
        || branch.ends_with('.')
        || branch
            .chars()
            .any(|ch| matches!(ch, '~' | '^' | ':' | '?' | '*' | '['))
        || branch
            .split('/')
            .any(|segment| segment.starts_with('.') || segment.ends_with(".lock"));
    if bad {
        return Err(HostError::new(
            "invalid_argument",
            format!("invalid branch `{branch}`"),
        ));
    }
    Ok(())
}

async fn git_ref_sha<H: Host>(
    host: &H,
    root: &str,
    reference: &str,
) -> Result<Option<String>, HostError> {
    let req = GitRefShaReq {
        root: root.to_owned(),
        reference: reference.to_owned(),
    };
    let sha: Option<String> = call_json(host, services::GIT_LOCAL, "ref_sha", &req).await?;
    Ok(sha.filter(|value| !value.trim().is_empty()))
}

async fn remote_branch_sha<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    target: RepoRef<'_>,
    branch: &str,
) -> Result<Option<String>, HostError> {
    let path = format!(
        "/repos/{}/{}/git/ref/heads/{}",
        url::percent_encode_segment(target.owner),
        url::percent_encode_segment(target.repo),
        url::encode_path_segments(branch)
    );
    let Some(value) = client::request_json_optional(host, cfg, "GET", &path).await? else {
        return Ok(None);
    };
    let sha = value["object"]["sha"]
        .as_str()
        .filter(|sha| !sha.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| HostError::new("missing_sha", "could not resolve remote branch SHA"))?;
    Ok(Some(sha))
}

async fn ensure_fast_forward<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    target: RepoRef<'_>,
    base: &str,
    head: &str,
) -> Result<(), HostError> {
    let path = format!(
        "/repos/{}/{}/compare/{}...{}",
        url::percent_encode_segment(target.owner),
        url::percent_encode_segment(target.repo),
        url::percent_encode_segment(base),
        url::percent_encode_segment(head)
    );
    let res = client::request_json(host, cfg, "GET", &path, None).await?;
    let status = res["status"].as_str().unwrap_or_default();
    if matches!(status, "ahead" | "identical") {
        return Ok(());
    }
    Err(HostError::new(
        "non_fast_forward",
        "The local branch cannot be pushed without rewriting remote history. Rebase or merge first.",
    ))
}

async fn push_capability_warning<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    target: RepoRef<'_>,
) -> Result<Option<String>, HostError> {
    let permissions = client::repo_permissions(host, cfg, target.owner, target.repo).await?;
    if permissions.can_push() != Some(false) {
        return Ok(None);
    }
    Ok(Some(format!(
        "GitHub account {} cannot push to {}/{}. Connect a write-capable account in Settings -> GitHub, then retry.",
        client::account_label(cfg),
        target.owner,
        target.repo
    )))
}

pub(crate) async fn execute<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    spec: &PushSpec,
) -> Result<ExecutedWrite, HostError> {
    let existing =
        git_ref_sha(host, &spec.root, &format!("{}^{{commit}}", spec.source_sha)).await?;
    if existing.as_deref() != Some(spec.source_sha.as_str()) {
        return Err(HostError::new(
            "commit_missing",
            "The approved local commit is no longer available in the repository.",
        ));
    }
    let target = RepoRef {
        owner: &spec.owner,
        repo: &spec.repo,
    };
    let current = remote_branch_sha(host, cfg, target, &spec.branch).await?;
    if current != spec.expected_remote_sha {
        return Err(HostError::new(
            "remote_ref_changed",
            "The remote branch changed after approval. Ask the agent to retry.",
        ));
    }
    if let Some(expected) = spec.expected_remote_sha.as_deref() {
        ensure_fast_forward(host, cfg, target, expected, &spec.source_sha).await?;
    }
    run_trusted_push(host, cfg, spec).await?;
    let confirmed = remote_branch_sha(host, cfg, target, &spec.branch).await?;
    if confirmed.as_deref() != Some(spec.source_sha.as_str()) {
        return Err(HostError::new(
            "push_unverified",
            "Git push finished but GitHub does not show the approved commit.",
        ));
    }
    Ok(ExecutedWrite {
        summary: format!(
            "Pushed branch {} to {}/{}",
            spec.branch, spec.owner, spec.repo
        ),
        value: json!({
            "branch": spec.branch,
            "sha": spec.source_sha,
            "repo": format!("{}/{}", spec.owner, spec.repo),
        }),
    })
}

async fn run_trusted_push<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    spec: &PushSpec,
) -> Result<(), HostError> {
    let expected = spec.expected_remote_sha.as_deref().unwrap_or_default();
    let lease = format!("refs/heads/{}:{expected}", spec.branch);
    let refspec = format!("{}:refs/heads/{}", spec.source_sha, spec.branch);
    let script = PUSH_SCRIPT
        .replace("@URL@", &shell_quote(&spec.remote_url))
        .replace("@REFSPEC@", &shell_quote(&refspec))
        .replace("@LEASE@", &shell_quote(&lease));
    let req = ShellRunReq {
        cwd: spec.root.clone(),
        command: script,
        timeout_ms: Some(120_000),
        session_id: None,
        stdin: Some(format!("{}\n", cfg.token)),
    };
    let res: ShellRunRes = call_json(host, services::SHELL_LOCAL, "run", &req)
        .await
        .map_err(push_unavailable)?;
    if res.exit_code == 0 {
        return Ok(());
    }
    let detail = if res.stderr.trim().is_empty() {
        res.stdout.trim()
    } else {
        res.stderr.trim()
    };
    Err(HostError::new(
        "github_push_failed",
        format!(
            "git push failed (exit {}): {}",
            res.exit_code,
            truncate_text(detail, 400)
        ),
    ))
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

const PUSH_SCRIPT: &str = r#"set -euo pipefail
IFS= read -r NACHO_TOKEN
DIR=$(mktemp -d)
cleanup() { rm -rf "$DIR"; }
trap cleanup EXIT
umask 077
printf '%s\n' "$NACHO_TOKEN" > "$DIR/token"
cat > "$DIR/helper.sh" <<'NACHO_HELPER'
#!/bin/sh
if [ "$1" = "get" ]; then
  cat >/dev/null
  printf 'username=x-access-token\n'
  printf 'password=%s\n' "$(cat "$NACHO_TOKEN_FILE")"
fi
NACHO_HELPER
chmod 700 "$DIR/helper.sh"
export NACHO_TOKEN_FILE="$DIR/token"
export GIT_TERMINAL_PROMPT=0
export GIT_CONFIG_GLOBAL=/dev/null
export GIT_CONFIG_SYSTEM=/dev/null
unset GIT_CONFIG_COUNT GIT_CONFIG_PARAMETERS
case "${PATH%%:*}" in */nacho-shell-*) PATH="${PATH#*:}";; esac
export PATH
git -c core.hooksPath=/dev/null -c credential.helper= -c credential.helper="$DIR/helper.sh" push --porcelain @URL@ @REFSPEC@ --force-with-lease=@LEASE@
"#;
