use nacho_contracts::github::GithubConfig;
use serde_json::Value;

use super::{ExecutionContext, ExecutedWrite, WriteOp, push};
use crate::commit;
use crate::host::{Host, HostError, decode};
use crate::ops::{
    self, CommentIssueArgs, CreateBranchArgs, CreateIssueArgs, CreatePrArgs, CreateRepoArgs,
    MergePrArgs, PutFileArgs,
};

pub(crate) async fn execute<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    op: &WriteOp,
    context: &ExecutionContext,
) -> Result<ExecutedWrite, HostError> {
    match op {
        WriteOp::Listener { plan, .. } => {
            let input = serde_json::json!({
                "plan":plan, "expected_generation":cfg.credential_generation,
                "expected_policy_revision":cfg.policy_revision
            });
            let value = host
                .call(
                    nacho_contracts::services::AUTOMATIONS,
                    "apply_listener",
                    input,
                )
                .await?;
            Ok(ExecutedWrite {
                summary: "Synchronized GitHub listener".into(),
                value,
            })
        }
        WriteOp::CreateRepo(args) => create_repo(host, cfg, args.clone()).await,
        WriteOp::CreateBranch { args, base_sha } => {
            create_branch(host, cfg, args.clone(), base_sha).await
        }
        WriteOp::PutFile { args, existing_sha } => {
            put_file(host, cfg, args.clone(), existing_sha.as_deref()).await
        }
        WriteOp::CommitFiles(args) => commit_files(host, cfg, args.clone()).await,
        WriteOp::CreatePr {
            args,
            head_sha,
            base_sha,
        } => create_pr(host, cfg, args.clone(), head_sha, base_sha).await,
        WriteOp::MergePr { args, head_sha } => merge_pr(host, cfg, args, head_sha).await,
        WriteOp::CreateIssue(args) => create_issue(host, cfg, args.clone()).await,
        WriteOp::CommentIssue(args) => comment_issue(host, cfg, args.clone()).await,
        WriteOp::PushBranch(spec) => push::execute(host, cfg, spec, context).await,
    }
}

async fn create_repo<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: CreateRepoArgs,
) -> Result<ExecutedWrite, HostError> {
    let value = ops::create_repo(host, cfg, args).await?;
    let full = value["full_name"].as_str().unwrap_or("repo");
    Ok(ExecutedWrite {
        summary: format!("Created GitHub repo {full}"),
        value,
    })
}

async fn create_branch<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: CreateBranchArgs,
    base_sha: &str,
) -> Result<ExecutedWrite, HostError> {
    let value = ops::create_branch(host, cfg, args, Some(base_sha)).await?;
    let branch = value["branch"].as_str().unwrap_or("branch");
    Ok(ExecutedWrite {
        summary: format!("Created branch {branch}"),
        value,
    })
}

async fn put_file<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: PutFileArgs,
    existing_sha: Option<&str>,
) -> Result<ExecutedWrite, HostError> {
    let value = ops::put_file(host, cfg, args, Some(existing_sha)).await?;
    let path = value["path"].as_str().unwrap_or("file");
    Ok(ExecutedWrite {
        summary: format!("Committed {path} to GitHub"),
        value,
    })
}

async fn commit_files<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: commit::CommitFilesArgs,
) -> Result<ExecutedWrite, HostError> {
    let value = commit::commit_files_with(host, cfg, args).await?;
    let branch = value["branch"].as_str().unwrap_or("branch");
    let committed = value["files_committed"].as_u64().unwrap_or(0);
    let deleted = value["files_deleted"].as_u64().unwrap_or(0);
    Ok(ExecutedWrite {
        summary: format!("Committed {committed} file(s), deleted {deleted} file(s) on {branch}"),
        value,
    })
}

async fn create_pr<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: CreatePrArgs,
    head_sha: &str,
    base_sha: &str,
) -> Result<ExecutedWrite, HostError> {
    let value = ops::create_pr(host, cfg, args, Some((head_sha, base_sha))).await?;
    let number = value["number"].as_u64().unwrap_or(0);
    Ok(ExecutedWrite {
        summary: format!("Opened PR #{number}"),
        value,
    })
}

async fn merge_pr<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: &MergePrArgs,
    head_sha: &str,
) -> Result<ExecutedWrite, HostError> {
    let value = ops::merge_pr_at(host, cfg, args, head_sha).await?;
    Ok(ExecutedWrite {
        summary: "Merged pull request".to_owned(),
        value,
    })
}

async fn create_issue<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: CreateIssueArgs,
) -> Result<ExecutedWrite, HostError> {
    let value = ops::create_issue(host, cfg, args).await?;
    let number = value["number"].as_u64().unwrap_or(0);
    Ok(ExecutedWrite {
        summary: format!("Created issue #{number}"),
        value,
    })
}

async fn comment_issue<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: CommentIssueArgs,
) -> Result<ExecutedWrite, HostError> {
    let value = ops::comment_issue(host, cfg, args).await?;
    Ok(ExecutedWrite {
        summary: "Posted GitHub comment".to_owned(),
        value,
    })
}

pub(crate) async fn execute_direct<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    match method {
        "create_repo" => ops::create_repo(host, cfg, decode::<CreateRepoArgs>(input)?).await,
        "create_branch" => {
            let args = decode::<CreateBranchArgs>(input)?;
            ops::create_branch(host, cfg, args, None).await
        }
        "put_file" => {
            let args = decode::<PutFileArgs>(input)?;
            ops::put_file(host, cfg, args, None).await
        }
        "commit_files" => commit::commit_files_with(host, cfg, decode(input)?).await,
        "create_pr" => {
            let args = decode::<CreatePrArgs>(input)?;
            ops::create_pr(host, cfg, args, None).await
        }
        "merge_pr" => {
            let args = decode::<MergePrArgs>(input)?;
            let head_sha =
                ops::pr_head_sha(host, cfg, &args.owner, &args.repo, args.number).await?;
            ops::merge_pr_at(host, cfg, &args, &head_sha).await
        }
        "create_issue" => ops::create_issue(host, cfg, decode::<CreateIssueArgs>(input)?).await,
        "comment_issue" => ops::comment_issue(host, cfg, decode::<CommentIssueArgs>(input)?).await,
        other => Err(HostError::new(
            "unknown_method",
            format!("unsupported github write {other}"),
        )),
    }
}
