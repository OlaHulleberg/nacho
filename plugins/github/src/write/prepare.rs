use nacho_contracts::github::GithubConfig;
use serde_json::Value;

use super::{PreparedWrite, WriteOp, push, truncate_text, validate_repo};
use crate::client;
use crate::commit;
use crate::host::{Host, HostError, decode};
use crate::ops::{
    self, CommentIssueArgs, CreateBranchArgs, CreateIssueArgs, CreatePrArgs, CreateRepoArgs,
    MergePrArgs, PutFileArgs,
};
use crate::url;

enum RepoNeed {
    Push,
    Triage,
}

pub(crate) async fn prepare<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    session_id: &str,
    tool_name: &str,
    arguments: Value,
) -> Result<PreparedWrite, HostError> {
    match tool_name {
        "github_listener" => prepare_listener(session_id, arguments),
        "github_create_repo" => prepare_create_repo(cfg, decode(arguments)?),
        "github_create_branch" => prepare_create_branch(host, cfg, decode(arguments)?).await,
        "github_put_file" => prepare_put_file(host, cfg, decode(arguments)?).await,
        "github_commit_files" => prepare_commit_files(host, cfg, decode(arguments)?).await,
        "github_create_pr" => prepare_create_pr(host, cfg, decode(arguments)?).await,
        "github_merge_pr" => prepare_merge_pr(host, cfg, decode(arguments)?).await,
        "github_create_issue" => prepare_create_issue(host, cfg, decode(arguments)?).await,
        "github_comment_issue" => prepare_comment_issue(host, cfg, decode(arguments)?).await,
        "github_push" => {
            let args = push::parse_args(arguments)?;
            push::prepare(host, cfg, session_id, args).await
        }
        other => Err(HostError::new(
            "unknown_tool",
            format!("github plugin does not provide tool {other}"),
        )),
    }
}

fn prepare_create_repo(
    cfg: &GithubConfig,
    args: CreateRepoArgs,
) -> Result<PreparedWrite, HostError> {
    let name = args.name.trim();
    if name.is_empty() {
        return Err(HostError::new("invalid_argument", "name is required"));
    }
    let visibility = if args.private { "private" } else { "public" };
    Ok(PreparedWrite {
        detail: format!(
            "Account {} · {visibility} repository · {}",
            client::account_label(cfg),
            truncate_text(args.description.as_deref().unwrap_or(""), 160)
        ),
        summary: format!("Create {visibility} repository {name}"),
        op: WriteOp::CreateRepo(args),
        warning: None,
    })
}

async fn prepare_create_branch<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: CreateBranchArgs,
) -> Result<PreparedWrite, HostError> {
    ops::validate_branch_args(&args)?;
    let warning = check_repo(host, cfg, &args.owner, &args.repo, RepoNeed::Push).await?;
    let base_sha =
        ops::resolve_ref_sha(host, cfg, &args.owner, &args.repo, &args.from_branch).await?;
    let summary = format!(
        "Create branch {} in {}/{}",
        args.branch, args.owner, args.repo
    );
    let detail = format!(
        "From {} @ {} · Account {}",
        args.from_branch,
        truncate_text(&base_sha, 12),
        client::account_label(cfg)
    );
    Ok(PreparedWrite {
        op: WriteOp::CreateBranch { args, base_sha },
        summary,
        detail,
        warning,
    })
}

async fn prepare_put_file<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: PutFileArgs,
) -> Result<PreparedWrite, HostError> {
    ops::validate_put_args(&args)?;
    let warning = check_repo(host, cfg, &args.owner, &args.repo, RepoNeed::Push).await?;
    let existing_sha = ops::resolve_file_sha(host, cfg, &args).await?;
    let branch = args.branch.as_deref().unwrap_or("default branch");
    let action = if existing_sha.is_some() {
        "Update"
    } else {
        "Create"
    };
    let summary = format!("{action} {} in {}/{}", args.path, args.owner, args.repo);
    let detail = format!(
        "{branch} · {} bytes · {} · Account {}",
        args.content.len(),
        truncate_text(args.message.trim(), 120),
        client::account_label(cfg)
    );
    Ok(PreparedWrite {
        op: WriteOp::PutFile { args, existing_sha },
        summary,
        detail,
        warning,
    })
}

async fn prepare_commit_files<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: commit::CommitFilesArgs,
) -> Result<PreparedWrite, HostError> {
    commit::validate_args(&args)?;
    let warning = check_repo(host, cfg, &args.owner, &args.repo, RepoNeed::Push).await?;
    let summary = format!(
        "Commit {} file change(s) on {}/{}:{}",
        args.files.len() + args.deleted_paths.len(),
        args.owner,
        args.repo,
        args.branch
    );
    let detail = format!(
        "Parent {} · {} added/updated · {} deleted · {} · Account {}",
        truncate_text(&args.parent_sha, 12),
        args.files.len(),
        args.deleted_paths.len(),
        truncate_text(args.message.trim(), 120),
        client::account_label(cfg)
    );
    Ok(PreparedWrite {
        op: WriteOp::CommitFiles(args),
        summary,
        detail,
        warning,
    })
}

async fn prepare_create_pr<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: CreatePrArgs,
) -> Result<PreparedWrite, HostError> {
    ops::validate_pr_args(&args)?;
    let cross_fork = args
        .head
        .split_once(':')
        .is_some_and(|(head_owner, _)| !head_owner.is_empty() && head_owner != args.owner);
    let warning = if cross_fork {
        None
    } else {
        check_repo(host, cfg, &args.owner, &args.repo, RepoNeed::Push).await?
    };
    let (head_sha, base_sha) = ops::resolve_pr_refs(host, cfg, &args).await?;
    let summary = format!("Open pull request in {}/{}", args.owner, args.repo);
    let detail = format!(
        "{} -> {} · head {} · base {} · {} · Account {}",
        args.head,
        args.base,
        truncate_text(&head_sha, 12),
        truncate_text(&base_sha, 12),
        truncate_text(args.title.trim(), 120),
        client::account_label(cfg)
    );
    Ok(PreparedWrite {
        op: WriteOp::CreatePr {
            args,
            head_sha,
            base_sha,
        },
        summary,
        detail,
        warning,
    })
}

async fn prepare_merge_pr<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: MergePrArgs,
) -> Result<PreparedWrite, HostError> {
    validate_merge_args(&args)?;
    let warning = check_repo(host, cfg, &args.owner, &args.repo, RepoNeed::Push).await?;
    let head_sha = ops::pr_head_sha(host, cfg, &args.owner, &args.repo, args.number).await?;
    let summary = format!(
        "Merge pull request #{} in {}/{}",
        args.number, args.owner, args.repo
    );
    let detail = format!(
        "Method {} · expected head {} · Account {}",
        args.method,
        truncate_text(&head_sha, 12),
        client::account_label(cfg)
    );
    Ok(PreparedWrite {
        op: WriteOp::MergePr { args, head_sha },
        summary,
        detail,
        warning,
    })
}

async fn prepare_create_issue<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: CreateIssueArgs,
) -> Result<PreparedWrite, HostError> {
    validate_repo(&args.owner, &args.repo)?;
    if args.title.trim().is_empty() {
        return Err(HostError::new("invalid_argument", "title is required"));
    }
    let warning = if args.labels.is_empty() {
        None
    } else {
        check_repo(host, cfg, &args.owner, &args.repo, RepoNeed::Triage).await?
    };
    let summary = format!("Create issue in {}/{}", args.owner, args.repo);
    let detail = format!(
        "{} · labels {} · Account {}",
        truncate_text(args.title.trim(), 120),
        if args.labels.is_empty() {
            "none".to_owned()
        } else {
            args.labels.join(", ")
        },
        client::account_label(cfg)
    );
    Ok(PreparedWrite {
        op: WriteOp::CreateIssue(args),
        summary,
        detail,
        warning,
    })
}

async fn prepare_comment_issue<H: Host>(
    _host: &H,
    cfg: &GithubConfig,
    args: CommentIssueArgs,
) -> Result<PreparedWrite, HostError> {
    validate_repo(&args.owner, &args.repo)?;
    url::validate_positive_number(args.number)?;
    if args.body.trim().is_empty() {
        return Err(HostError::new(
            "invalid_argument",
            "comment body is required",
        ));
    }
    let warning = None;
    let summary = format!(
        "Comment on #{} in {}/{}",
        args.number, args.owner, args.repo
    );
    let detail = format!(
        "{} · Account {}",
        truncate_text(args.body.trim(), 180),
        client::account_label(cfg)
    );
    Ok(PreparedWrite {
        op: WriteOp::CommentIssue(args),
        summary,
        detail,
        warning,
    })
}

pub(crate) fn validate_direct(method: &str, input: &Value) -> Result<(), HostError> {
    match method {
        "create_repo" => {
            let args: CreateRepoArgs = decode(input.clone())?;
            if args.name.trim().is_empty() {
                return Err(HostError::new("invalid_argument", "name is required"));
            }
            Ok(())
        }
        "create_branch" => {
            let args: CreateBranchArgs = decode(input.clone())?;
            ops::validate_branch_args(&args)
        }
        "put_file" => {
            let args: PutFileArgs = decode(input.clone())?;
            ops::validate_put_args(&args)
        }
        "commit_files" => {
            let args: commit::CommitFilesArgs = decode(input.clone())?;
            commit::validate_args(&args).map(|_| ())
        }
        "create_pr" => {
            let args: CreatePrArgs = decode(input.clone())?;
            ops::validate_pr_args(&args)
        }
        "merge_pr" => {
            let args: MergePrArgs = decode(input.clone())?;
            validate_merge_args(&args)
        }
        "create_issue" => {
            let args: CreateIssueArgs = decode(input.clone())?;
            validate_repo(&args.owner, &args.repo)?;
            if args.title.trim().is_empty() {
                return Err(HostError::new("invalid_argument", "title is required"));
            }
            Ok(())
        }
        "comment_issue" => {
            let args: CommentIssueArgs = decode(input.clone())?;
            validate_repo(&args.owner, &args.repo)?;
            url::validate_positive_number(args.number)?;
            if args.body.trim().is_empty() {
                return Err(HostError::new(
                    "invalid_argument",
                    "comment body is required",
                ));
            }
            Ok(())
        }
        other => Err(HostError::new(
            "unknown_method",
            format!("unsupported github write {other}"),
        )),
    }
}

pub(crate) fn validate_merge_args(args: &MergePrArgs) -> Result<(), HostError> {
    validate_repo(&args.owner, &args.repo)?;
    url::validate_positive_number(args.number)?;
    if !matches!(args.method.as_str(), "squash" | "merge" | "rebase") {
        return Err(HostError::new(
            "invalid_argument",
            "method must be squash, merge, or rebase",
        ));
    }
    Ok(())
}

async fn check_repo<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    owner: &str,
    repo: &str,
    need: RepoNeed,
) -> Result<Option<String>, HostError> {
    let permissions = client::repo_permissions(host, cfg, owner, repo).await?;
    let allowed = match need {
        RepoNeed::Push => permissions.can_push(),
        RepoNeed::Triage => permissions.can_triage_issues(),
    };
    Ok(match allowed {
        Some(false) => Some(permission_warning(cfg, owner, repo)),
        _ => None,
    })
}

fn permission_warning(cfg: &GithubConfig, owner: &str, repo: &str) -> String {
    format!(
        "GitHub account {} cannot write to {owner}/{repo}. Connect a write-capable account in Settings → GitHub, then retry.",
        client::account_label(cfg)
    )
}

fn prepare_listener(session: &str, plan: Value) -> Result<PreparedWrite, HostError> {
    let bad = || HostError::new("invalid_listener", "Invalid listener change");
    let (owner, repo) = plan["config"]["repository"]
        .as_str()
        .and_then(|s| s.split_once('/'))
        .ok_or_else(bad)?;
    validate_repo(owner, repo)?;
    if plan["session"] != session {
        return Err(bad());
    }
    let verb = match plan["action"].as_str() {
        Some("listener_create") => "Create",
        Some("listener_pause") => "Pause",
        Some("listener_resume") => "Enable",
        Some("listener_update") => "Update",
        Some("listener_delete") => "Remove",
        _ => return Err(bad()),
    };
    let events = plan["config"]["events"]
        .as_array()
        .ok_or_else(bad)?
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    Ok(PreparedWrite {
        summary: format!("{verb} GitHub webhook on {owner}/{repo}"),
        detail: format!(
            "GitHub sends events to your Worker. Listener code may call harness tools autonomously with this thread’s access. Events: {events}"
        ),
        warning: None,
        op: WriteOp::Listener {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            plan,
        },
    })
}
