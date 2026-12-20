use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use nacho_contracts::github::{GithubConfig, GithubStatusRes};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::client;
use crate::host::{Host, HostError};
use crate::url::{
    encode_path_segments, percent_encode_segment, repo_prefix, validate_and_encode_file_path,
    validate_positive_number, validate_ref_name, validate_state,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CreateRepoArgs {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default = "default_true")]
    pub private: bool,
    #[serde(default)]
    pub auto_init: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CreateBranchArgs {
    pub owner: String,
    pub repo: String,
    pub branch: String,
    #[serde(default = "default_main")]
    pub from_branch: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct GetFileArgs {
    pub owner: String,
    pub repo: String,
    pub path: String,
    #[serde(default)]
    pub ref_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PutFileArgs {
    pub owner: String,
    pub repo: String,
    pub path: String,
    pub content: String,
    pub message: String,
    #[serde(default)]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CreatePrArgs {
    pub owner: String,
    pub repo: String,
    pub title: String,
    pub head: String,
    #[serde(default = "default_main")]
    pub base: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub draft: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ListPrsArgs {
    pub owner: String,
    pub repo: String,
    #[serde(default = "default_open")]
    pub state: String,
    #[serde(default = "default_page")]
    pub page: u64,
    #[serde(default = "default_per_page")]
    pub per_page: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ReadPrArgs {
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct MergePrArgs {
    pub owner: String,
    pub repo: String,
    pub number: u64,
    #[serde(default = "default_squash")]
    pub method: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CreateIssueArgs {
    pub owner: String,
    pub repo: String,
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub labels: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ListIssuesArgs {
    pub owner: String,
    pub repo: String,
    #[serde(default = "default_open")]
    pub state: String,
    #[serde(default = "default_page")]
    pub page: u64,
    #[serde(default = "default_per_page")]
    pub per_page: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ReadIssueArgs {
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CommentIssueArgs {
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub body: String,
}

fn default_true() -> bool {
    true
}

fn default_main() -> String {
    "main".to_owned()
}

fn default_open() -> String {
    "open".to_owned()
}

fn default_squash() -> String {
    "squash".to_owned()
}

fn default_page() -> u64 {
    1
}

fn default_per_page() -> u64 {
    20
}

fn validate_pagination(page: u64, per_page: u64) -> Result<(), HostError> {
    if page == 0 {
        return Err(HostError::new("invalid_argument", "page must be >= 1"));
    }
    if !(1..=100).contains(&per_page) {
        return Err(HostError::new(
            "invalid_argument",
            "per_page must be between 1 and 100",
        ));
    }
    Ok(())
}

pub(crate) async fn whoami<H: Host>(host: &H) -> Result<GithubStatusRes, HostError> {
    let cfg = client::require_config(host).await?;
    Ok(client::status_from_config(Some(&cfg)))
}

pub(crate) async fn create_repo<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: CreateRepoArgs,
) -> Result<Value, HostError> {
    let body = json!({
        "name": args.name.trim(),
        "description": args.description.unwrap_or_default(),
        "private": args.private,
        "auto_init": args.auto_init,
    });
    let res = client::request_json(host, cfg, "POST", "/user/repos", Some(&body)).await?;
    Ok(json!({
        "full_name": res["full_name"],
        "html_url": res["html_url"],
        "clone_url": res["clone_url"],
        "private": res["private"],
        "default_branch": res["default_branch"],
    }))
}

pub(crate) fn validate_branch_args(args: &CreateBranchArgs) -> Result<(), HostError> {
    repo_prefix(&args.owner, &args.repo)?;
    validate_ref_name("from_branch", &args.from_branch)?;
    validate_ref_name("branch", &args.branch)
}

pub(crate) async fn resolve_ref_sha<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    owner: &str,
    repo: &str,
    branch: &str,
) -> Result<String, HostError> {
    let prefix = repo_prefix(owner, repo)?;
    validate_ref_name("branch", branch)?;
    let ref_path = format!(
        "{prefix}/git/ref/heads/{}",
        encode_path_segments(branch),
    );
    let base_ref = client::request_json(host, cfg, "GET", &ref_path, None).await?;
    base_ref["object"]["sha"]
        .as_str()
        .filter(|sha| !sha.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| HostError::new("missing_sha", "could not resolve branch SHA"))
}

pub(crate) async fn create_branch_at<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: &CreateBranchArgs,
    base_sha: &str,
) -> Result<Value, HostError> {
    let prefix = repo_prefix(&args.owner, &args.repo)?;
    let create_path = format!("{prefix}/git/refs");
    let body = json!({
        "ref": format!("refs/heads/{}", args.branch),
        "sha": base_sha,
    });
    let created = client::request_json(host, cfg, "POST", &create_path, Some(&body)).await?;
    Ok(json!({
        "branch": args.branch,
        "sha": created["object"]["sha"],
        "ref": created["ref"],
    }))
}

pub(crate) async fn create_branch<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: CreateBranchArgs,
    expected_base_sha: Option<&str>,
) -> Result<Value, HostError> {
    validate_branch_args(&args)?;
    let current = resolve_ref_sha(host, cfg, &args.owner, &args.repo, &args.from_branch).await?;
    if let Some(expected) = expected_base_sha
        && expected != current
    {
        return Err(HostError::new(
            "branch_head_mismatch",
            format!(
                "source branch `{}` moved from {expected} to {current}",
                args.from_branch
            ),
        ));
    }
    create_branch_at(host, cfg, &args, &current).await
}

pub(crate) async fn get_file<H: Host>(host: &H, args: GetFileArgs) -> Result<Value, HostError> {
    let prefix = repo_prefix(&args.owner, &args.repo)?;
    let encoded_path = validate_and_encode_file_path(&args.path)?;
    let encoded_ref = match args.ref_name.as_deref().filter(|v| !v.is_empty()) {
        Some(reference) => {
            validate_ref_name("ref_name", reference)?;
            Some(percent_encode_segment(reference))
        }
        None => None,
    };
    let cfg = client::require_config(host).await?;
    let path = match encoded_ref {
        Some(reference) => format!("{prefix}/contents/{encoded_path}?ref={reference}"),
        None => format!("{prefix}/contents/{encoded_path}"),
    };
    let res = client::request_json(host, &cfg, "GET", &path, None).await?;
    let encoded = res["content"]
        .as_str()
        .unwrap_or_default()
        .replace('\n', "");
    let decoded = STANDARD
        .decode(encoded.as_bytes())
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .unwrap_or_default();
    Ok(json!({
        "path": res["path"],
        "sha": res["sha"],
        "content": decoded,
    }))
}

fn put_paths(args: &PutFileArgs) -> Result<(String, String), HostError> {
    let prefix = repo_prefix(&args.owner, &args.repo)?;
    let encoded_path = validate_and_encode_file_path(&args.path)?;
    let branch = args.branch.as_deref().filter(|v| !v.is_empty());
    let put_path = match branch {
        Some(name) => {
            validate_ref_name("branch", name)?;
            format!("{prefix}/contents/{encoded_path}")
        }
        None => format!("{prefix}/contents/{encoded_path}"),
    };
    let get_path = match branch {
        Some(name) => format!("{put_path}?ref={}", percent_encode_segment(name)),
        None => put_path.clone(),
    };
    Ok((put_path, get_path))
}

pub(crate) fn validate_put_args(args: &PutFileArgs) -> Result<(), HostError> {
    put_paths(args)?;
    if args.message.trim().is_empty() {
        return Err(HostError::new("invalid_message", "commit message must not be empty"));
    }
    Ok(())
}

pub(crate) async fn resolve_file_sha<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: &PutFileArgs,
) -> Result<Option<String>, HostError> {
    let (_, get_path) = put_paths(args)?;
    let existing = client::request_json_optional(host, cfg, "GET", &get_path).await?;
    Ok(existing.and_then(|val| {
        val.get("sha")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }))
}

pub(crate) async fn put_file_at<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: &PutFileArgs,
    existing_sha: Option<&str>,
) -> Result<Value, HostError> {
    let (put_path, _) = put_paths(args)?;
    let branch = args
        .branch
        .clone()
        .filter(|value| !value.is_empty());
    let mut body = json!({
        "message": crate::coauthor::message_with_coauthor(cfg, &args.message),
        "content": STANDARD.encode(args.content.as_bytes()),
    });
    if let Some(branch) = branch {
        body["branch"] = json!(branch);
    }
    if let Some(sha) = existing_sha {
        body["sha"] = json!(sha);
    }
    let res = client::request_json(host, cfg, "PUT", &put_path, Some(&body)).await?;
    Ok(json!({
        "path": res["content"]["path"],
        "sha": res["content"]["sha"],
        "commit_sha": res["commit"]["sha"],
    }))
}

pub(crate) async fn put_file<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: PutFileArgs,
    expected_sha: Option<Option<&str>>,
) -> Result<Value, HostError> {
    let current = resolve_file_sha(host, cfg, &args).await?;
    if let Some(expected) = expected_sha
        && expected != current.as_deref()
    {
        return Err(HostError::new(
            "file_changed",
            format!(
                "`{}` changed since approval (expected {}, found {})",
                args.path,
                expected.unwrap_or("absent"),
                current.as_deref().unwrap_or("absent")
            ),
        ));
    }
    put_file_at(host, cfg, &args, current.as_deref()).await
}

pub(crate) fn validate_pr_args(args: &CreatePrArgs) -> Result<(), HostError> {
    repo_prefix(&args.owner, &args.repo)?;
    if args.title.trim().is_empty() {
        return Err(HostError::new("invalid_argument", "title is required"));
    }
    validate_ref_name("head", args.head.split(':').next_back().unwrap_or_default())?;
    validate_ref_name("base", &args.base)
}

pub(crate) fn split_pr_head<'a>(owner: &'a str, head: &'a str) -> (&'a str, &'a str) {
    match head.split_once(':') {
        Some((head_owner, branch)) => (head_owner, branch),
        None => (owner, head),
    }
}

pub(crate) async fn resolve_pr_refs<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: &CreatePrArgs,
) -> Result<(String, String), HostError> {
    validate_pr_args(args)?;
    let (head_owner, head_branch) = split_pr_head(&args.owner, &args.head);
    let head_sha =
        resolve_ref_sha(host, cfg, head_owner, &args.repo, head_branch).await?;
    let base_sha = resolve_ref_sha(host, cfg, &args.owner, &args.repo, &args.base).await?;
    Ok((head_sha, base_sha))
}

pub(crate) async fn create_pr<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: CreatePrArgs,
    expected_refs: Option<(&str, &str)>,
) -> Result<Value, HostError> {
    validate_pr_args(&args)?;
    if let Some((head_sha, base_sha)) = expected_refs {
        let (current_head, current_base) = resolve_pr_refs(host, cfg, &args).await?;
        if current_head != head_sha || current_base != base_sha {
            return Err(HostError::new(
                "pr_refs_changed",
                "Pull request head or base branch changed since approval.",
            ));
        }
    }
    let prefix = repo_prefix(&args.owner, &args.repo)?;
    let path = format!("{prefix}/pulls");
    let body = json!({
        "title": args.title,
        "head": args.head,
        "base": args.base,
        "body": args.body.clone().unwrap_or_default(),
        "draft": args.draft,
    });
    let res = client::request_json(host, cfg, "POST", &path, Some(&body)).await?;
    Ok(pr_summary(&res))
}

pub(crate) async fn list_prs<H: Host>(host: &H, args: ListPrsArgs) -> Result<Value, HostError> {
    let prefix = repo_prefix(&args.owner, &args.repo)?;
    let state = validate_state(&args.state)?;
    validate_pagination(args.page, args.per_page)?;
    let cfg = client::require_config(host).await?;
    let path = format!(
        "{prefix}/pulls?state={state}&page={}&per_page={}",
        args.page, args.per_page,
    );
    let res = client::request_json(host, &cfg, "GET", &path, None).await?;
    let raw_len = res.as_array().map_or(0, Vec::len);
    let items: Vec<Value> = res
        .as_array()
        .map(|arr| arr.iter().map(pr_summary).collect())
        .unwrap_or_default();
    Ok(json!({
        "pull_requests": items,
        "page": args.page,
        "per_page": args.per_page,
        "has_more": raw_len >= args.per_page as usize,
    }))
}

pub(crate) async fn read_pr<H: Host>(host: &H, args: ReadPrArgs) -> Result<Value, HostError> {
    let prefix = repo_prefix(&args.owner, &args.repo)?;
    validate_positive_number(args.number)?;
    let cfg = client::require_config(host).await?;
    let path = format!("{prefix}/pulls/{}", args.number);
    let pr = client::request_json(host, &cfg, "GET", &path, None).await?;
    let sha = pr["head"]["sha"].as_str().unwrap_or_default();
    let checks = if sha.is_empty() {
        Value::Null
    } else {
        let check_path = format!(
            "{prefix}/commits/{}/check-runs",
            percent_encode_segment(sha),
        );
        client::request_json(host, &cfg, "GET", &check_path, None)
            .await
            .unwrap_or(Value::Null)
    };
    let mut summary = pr_summary(&pr);
    summary["body"] = pr["body"].clone();
    summary["mergeable"] = pr["mergeable"].clone();
    summary["additions"] = pr["additions"].clone();
    summary["deletions"] = pr["deletions"].clone();
    summary["changed_files"] = pr["changed_files"].clone();
    summary["check_runs"] = checks["check_runs"].clone();
    Ok(summary)
}

pub(crate) async fn pr_head_sha<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    owner: &str,
    repo: &str,
    number: u64,
) -> Result<String, HostError> {
    let prefix = repo_prefix(owner, repo)?;
    validate_positive_number(number)?;
    let path = format!("{prefix}/pulls/{number}");
    let pr = client::request_json(host, cfg, "GET", &path, None).await?;
    pr["head"]["sha"]
        .as_str()
        .filter(|sha| !sha.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| HostError::new("missing_sha", "Pull request head SHA unavailable"))
}

pub(crate) async fn merge_pr_at<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: &MergePrArgs,
    expected_head_sha: &str,
) -> Result<Value, HostError> {
    let prefix = repo_prefix(&args.owner, &args.repo)?;
    validate_positive_number(args.number)?;
    let path = format!("{prefix}/pulls/{}/merge", args.number);
    let body = json!({
        "merge_method": args.method,
        "sha": expected_head_sha,
    });
    let res = client::request_json(host, cfg, "PUT", &path, Some(&body)).await?;
    if res["merged"] != Value::Bool(true) {
        let detail = res["message"]
            .as_str()
            .unwrap_or("GitHub did not confirm the merge");
        return Err(HostError::new(
            "merge_not_confirmed",
            format!("Pull request was not merged: {detail}"),
        ));
    }
    Ok(json!({
        "merged": true,
        "sha": res["sha"],
        "message": res["message"],
    }))
}

pub(crate) async fn create_issue<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: CreateIssueArgs,
) -> Result<Value, HostError> {
    let prefix = repo_prefix(&args.owner, &args.repo)?;
    if args.title.trim().is_empty() {
        return Err(HostError::new("invalid_argument", "title is required"));
    }
    let path = format!("{prefix}/issues");
    let body = json!({
        "title": args.title,
        "body": args.body.unwrap_or_default(),
        "labels": args.labels,
    });
    let res = client::request_json(host, cfg, "POST", &path, Some(&body)).await?;
    Ok(issue_summary(&res))
}

pub(crate) async fn list_issues<H: Host>(
    host: &H,
    args: ListIssuesArgs,
) -> Result<Value, HostError> {
    let prefix = repo_prefix(&args.owner, &args.repo)?;
    let state = validate_state(&args.state)?;
    validate_pagination(args.page, args.per_page)?;
    let cfg = client::require_config(host).await?;
    let path = format!(
        "{prefix}/issues?state={state}&page={}&per_page={}",
        args.page, args.per_page,
    );
    let res = client::request_json(host, &cfg, "GET", &path, None).await?;
    let raw_len = res.as_array().map_or(0, Vec::len);
    let items: Vec<Value> = res
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter(|item| item.get("pull_request").is_none())
                .map(issue_summary)
                .collect()
        })
        .unwrap_or_default();
    Ok(json!({
        "issues": items,
        "page": args.page,
        "per_page": args.per_page,
        "has_more": raw_len >= args.per_page as usize,
    }))
}

pub(crate) async fn read_issue<H: Host>(host: &H, args: ReadIssueArgs) -> Result<Value, HostError> {
    let prefix = repo_prefix(&args.owner, &args.repo)?;
    validate_positive_number(args.number)?;
    let cfg = client::require_config(host).await?;
    let path = format!("{prefix}/issues/{}", args.number);
    let issue = client::request_json(host, &cfg, "GET", &path, None).await?;
    if issue.get("pull_request").is_some_and(|v| !v.is_null()) {
        return Err(HostError::new(
            "not_an_issue",
            format!(
                "number {} is a pull request, not an issue",
                args.number
            ),
        ));
    }
    let mut summary = issue_summary(&issue);
    summary["body"] = issue["body"].clone();
    Ok(summary)
}

pub(crate) async fn comment_issue<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    args: CommentIssueArgs,
) -> Result<Value, HostError> {
    let prefix = repo_prefix(&args.owner, &args.repo)?;
    validate_positive_number(args.number)?;
    let path = format!("{prefix}/issues/{}/comments", args.number);
    let body = json!({ "body": args.body });
    let res = client::request_json(host, cfg, "POST", &path, Some(&body)).await?;
    Ok(json!({
        "id": res["id"],
        "html_url": res["html_url"],
    }))
}

fn pr_summary(pr: &Value) -> Value {
    json!({
        "number": pr["number"],
        "title": pr["title"],
        "state": pr["state"],
        "draft": pr["draft"],
        "html_url": pr["html_url"],
        "head": pr["head"]["ref"],
        "head_sha": pr["head"]["sha"],
        "base": pr["base"]["ref"],
    })
}

fn issue_summary(issue: &Value) -> Value {
    json!({
        "number": issue["number"],
        "title": issue["title"],
        "state": issue["state"],
        "html_url": issue["html_url"],
    })
}
