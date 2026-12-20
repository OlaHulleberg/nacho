use nacho_contracts::github::GithubConfig;
use nacho_contracts::projects::{
    GitIsAncestorReq, GitPushExactReq, GitPushExactRes, GitRefShaReq, ProjectInfo,
};
use nacho_contracts::services;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{
    ExecutedWrite, ExecutionContext, PreparedWrite, WriteOp, truncate_text, validate_repo,
    validate_sha,
};
use crate::client;
use crate::host::{Host, HostError, call_json};
use crate::url;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PushArgs {
    #[serde(default)]
    pub branch: Option<String>,
}

pub(crate) fn parse_args(arguments: serde_json::Value) -> Result<PushArgs, HostError> {
    let args: PushArgs = serde_json::from_value(arguments)
        .map_err(|error| HostError::new("invalid_argument", error.to_string()))?;
    if let Some(branch) = args.branch.as_deref()
        && branch.trim().is_empty()
    {
        return Err(HostError::new(
            "invalid_argument",
            "branch must not be empty",
        ));
    }
    Ok(args)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CloudPushSpec {
    pub root_session_id: String,
    pub workspace_session_id: String,
    pub logical_session_id: String,
    pub binding_generation: u64,
    pub repo_id: Option<u64>,
    pub credential_generation: u64,
    pub policy_revision: u64,
    pub provider_id: String,
    pub provider_service: String,
    pub instance_id: String,
    pub instance_generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum PushTarget {
    Local { root: String, remote_url: String },
    Cloud(CloudPushSpec),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PushSpec {
    pub owner: String,
    pub repo: String,
    pub branch: String,
    #[serde(default)]
    pub ref_name: String,
    pub source_sha: String,
    pub expected_remote_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    pub target: PushTarget,
}

impl PushSpec {
    pub(crate) fn full_ref(&self) -> String {
        let trimmed = self.ref_name.trim();
        if trimmed.is_empty() {
            format!("refs/heads/{}", self.branch)
        } else {
            trimmed.to_owned()
        }
    }

    pub(crate) fn is_delete(&self) -> bool {
        self.source_sha.bytes().all(|byte| byte == b'0')
    }
}

#[derive(Clone, Copy)]
pub(crate) struct RepoRef<'a> {
    pub owner: &'a str,
    pub repo: &'a str,
}

pub(crate) async fn prepare<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    session_id: &str,
    args: PushArgs,
) -> Result<PreparedWrite, HostError> {
    if host.cloud() {
        return super::push_cloud::prepare(host, cfg, session_id, args).await;
    }
    let (project, branch, remote_url) = resolve_project(host, session_id, args).await?;
    let (host_name, owner, repo) = parse_remote(&remote_url, cfg)?;
    validate_repo(&owner, &repo)?;
    super::policy::validate_branch_policy(host, &owner, &repo, &branch).await?;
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
        ensure_fast_forward(host, &project.root_path, expected, &source_sha).await?;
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
        op: WriteOp::PushBranch(Box::new(PushSpec {
            owner,
            repo,
            branch: branch.clone(),
            ref_name: format!("refs/heads/{branch}"),
            source_sha,
            expected_remote_sha,
            root: Some(project.root_path.clone()),
            remote_url: Some(remote_url.clone()),
            target: PushTarget::Local {
                root: project.root_path,
                remote_url,
            },
        })),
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
    let project = super::bound_session_project(host, session_id)
        .await
        .map_err(push_unavailable)?
        .ok_or_else(|| {
            HostError::new(
                "push_requires_project",
                "Bind this thread to a workspace project before pushing.",
            )
        })?;
    let branch = match args.branch {
        Some(branch) => branch.trim().to_owned(),
        None => project
            .git_branch
            .clone()
            .unwrap_or_default()
            .trim()
            .to_owned(),
    };
    if branch.is_empty() {
        return Err(HostError::new(
            "push_requires_branch",
            "The project has no checked-out branch to push.",
        ));
    }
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
            "Managed pushing is only available for local workspace threads; use normal git in a bound workspace.",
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

fn expected_push_host(cfg: &GithubConfig) -> Result<String, HostError> {
    let host = client::extract_url_host(client::api_base(cfg)).unwrap_or_default();
    if host.is_empty() {
        return Err(invalid_remote());
    }
    Ok(if host == "api.github.com" {
        "github.com".to_owned()
    } else {
        host
    })
}

fn parse_remote(raw: &str, cfg: &GithubConfig) -> Result<(String, String, String), HostError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(invalid_remote());
    }
    let (host, path) = parse_remote_parts(trimmed)?;
    if host != expected_push_host(cfg)? {
        return Err(invalid_remote());
    }
    validate_remote_path(host, &path)
}

fn parse_remote_parts(raw: &str) -> Result<(String, String), HostError> {
    if let Some((scheme, rest)) = raw.split_once("://") {
        if !matches!(
            scheme.to_ascii_lowercase().as_str(),
            "https" | "http" | "ssh" | "git+ssh"
        ) {
            return Err(invalid_remote());
        }
        let (authority, path) = rest.split_once('/').ok_or_else(invalid_remote)?;
        let host = remote_host(authority)?;
        return Ok((host, path.to_owned()));
    }
    let (left, path) = raw.split_once(':').ok_or_else(invalid_remote)?;
    if left.contains('/') || left.is_empty() {
        return Err(invalid_remote());
    }
    let host = remote_host(left)?;
    Ok((host, path.to_owned()))
}

fn remote_host(authority: &str) -> Result<String, HostError> {
    let without_user = authority.rsplit('@').next().unwrap_or_default();
    let mut parts = without_user.split(':');
    let host = parts.next().unwrap_or_default().to_ascii_lowercase();
    let port = parts.next();
    if parts.next().is_some() {
        return Err(invalid_remote());
    }
    if port.is_some_and(|value| !value.bytes().all(|byte| byte.is_ascii_digit())) {
        return Err(invalid_remote());
    }
    let valid = !host.is_empty()
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'));
    if valid {
        Ok(host)
    } else {
        Err(invalid_remote())
    }
}

fn validate_remote_path(host: String, path: &str) -> Result<(String, String, String), HostError> {
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, repo) = path.split_once('/').ok_or_else(invalid_remote)?;
    if repo.contains('/') {
        return Err(invalid_remote());
    }
    validate_repo(owner, repo)?;
    Ok((host, owner.to_owned(), repo.to_owned()))
}

fn invalid_remote() -> HostError {
    HostError::new(
        "push_requires_github_remote",
        "The project origin is not a supported GitHub repository remote.",
    )
}

pub(crate) fn validate_branch(branch: &str) -> Result<(), HostError> {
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

pub(crate) async fn remote_ref_sha<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    target: RepoRef<'_>,
    ref_name: &str,
) -> Result<Option<String>, HostError> {
    let (kind, name) = if let Some(name) = ref_name.strip_prefix("refs/heads/") {
        ("heads", name)
    } else if let Some(name) = ref_name.strip_prefix("refs/tags/") {
        ("tags", name)
    } else {
        return Err(HostError::new("invalid_argument", "invalid Git ref"));
    };
    let path = format!(
        "/repos/{}/{}/git/ref/{kind}/{}",
        url::percent_encode_segment(target.owner),
        url::percent_encode_segment(target.repo),
        url::encode_path_segments(name)
    );
    let Some(value) = client::request_json_optional(host, cfg, "GET", &path).await? else {
        return Ok(None);
    };
    let sha = value["object"]["sha"]
        .as_str()
        .filter(|sha| !sha.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| HostError::new("missing_sha", "could not resolve remote ref SHA"))?;
    Ok(Some(sha))
}

pub(crate) async fn remote_branch_sha<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    target: RepoRef<'_>,
    branch: &str,
) -> Result<Option<String>, HostError> {
    remote_ref_sha(host, cfg, target, &format!("refs/heads/{branch}")).await
}

async fn ensure_fast_forward<H: Host>(
    host: &H,
    root: &str,
    base: &str,
    head: &str,
) -> Result<(), HostError> {
    let req = GitIsAncestorReq {
        root: root.to_owned(),
        ancestor: base.to_owned(),
        descendant: head.to_owned(),
    };
    let ancestor: bool = call_json(host, services::GIT_LOCAL, "is_ancestor", &req).await?;
    if ancestor {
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
        "GitHub account {} cannot push to {}/{}. Connect a write-capable account in Settings → GitHub, then retry.",
        client::account_label(cfg),
        target.owner,
        target.repo
    )))
}

pub(crate) async fn execute<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    spec: &PushSpec,
    context: &ExecutionContext,
) -> Result<ExecutedWrite, HostError> {
    match &spec.target {
        PushTarget::Cloud(cloud) => {
            super::push_cloud::execute(host, cfg, spec, cloud, context).await
        }
        PushTarget::Local { root, remote_url } => {
            execute_local(host, cfg, spec, root, remote_url).await
        }
    }
}

async fn execute_local<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    spec: &PushSpec,
    root: &str,
    remote_url: &str,
) -> Result<ExecutedWrite, HostError> {
    let existing = git_ref_sha(host, root, &format!("{}^{{commit}}", spec.source_sha)).await?;
    if existing.as_deref() != Some(spec.source_sha.as_str()) {
        return Err(HostError::new(
            "commit_missing",
            "The approved local commit is no longer available in the repository.",
        ));
    }
    let expected_host = expected_push_host(cfg)?;
    if !remote_url.starts_with(&format!("https://{expected_host}/")) {
        return Err(invalid_remote());
    }
    let (_, reviewed_owner, reviewed_repo) = parse_remote(remote_url, cfg)?;
    if reviewed_owner != spec.owner || reviewed_repo != spec.repo {
        return Err(invalid_remote());
    }
    let target = RepoRef {
        owner: &spec.owner,
        repo: &spec.repo,
    };
    let ref_name = spec.full_ref();
    let current = remote_ref_sha(host, cfg, target, &ref_name).await?;
    if current != spec.expected_remote_sha {
        return Err(HostError::new(
            "remote_ref_changed",
            "The remote branch changed after approval. Ask the agent to retry.",
        ));
    }
    if let Some(expected) = spec.expected_remote_sha.as_deref() {
        ensure_fast_forward(host, root, expected, &spec.source_sha).await?;
    }
    run_local_push(host, spec, root, remote_url).await?;
    let confirmed = remote_ref_sha(host, cfg, target, &ref_name).await?;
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

async fn run_local_push<H: Host>(
    host: &H,
    spec: &PushSpec,
    root: &str,
    remote_url: &str,
) -> Result<(), HostError> {
    let req = GitPushExactReq {
        root: root.to_owned(),
        remote: "origin".to_owned(),
        remote_url: remote_url.to_owned(),
        source_oid: spec.source_sha.clone(),
        refspec: format!("{}:{}", spec.source_sha, spec.full_ref()),
        expected_old_oid: spec.expected_remote_sha.clone(),
        timeout_ms: Some(120_000),
    };
    let res: GitPushExactRes = call_json(host, services::GIT_LOCAL, "push_exact", &req)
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
