use nacho_contracts::github::{
    GithubCloudAccountView, GithubCloudEffectivePolicy, GithubCloudRepoPolicy,
    GithubCloudWritePolicy, GithubConfig,
};

use crate::policy_rules::{effective_cloud_policy, github_branch_push_allowed};
use nacho_contracts::workspace_git::WorkspaceGitAuthorizationBasis as Basis;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{WriteOp, WritePolicy, load_policy};
use crate::client;
use crate::host::{Host, HostError, decode, encode};
use crate::{store, url};

const RULES: &str = "repository_rules";
const GRANT_PREFIX: &str = "thread_grant:";

#[derive(Default, Serialize, Deserialize)]
struct Rules {
    revision: u64,
    repos: Vec<GithubCloudRepoPolicy>,
}

async fn rules<H: Host>(host: &H) -> Result<(Rules, Option<Value>), HostError> {
    let raw = store::get_value(host, RULES).await?;
    let rules = raw.clone().map(decode).transpose()?.unwrap_or_default();
    Ok((rules, raw))
}

pub(crate) async fn local_view<H: Host>(host: &H) -> Result<GithubCloudAccountView, HostError> {
    let (rules, _) = rules(host).await?;
    Ok(GithubCloudAccountView {
        policy: match load_policy(host).await? {
            WritePolicy::FullAccess => GithubCloudWritePolicy::FullAccess,
            WritePolicy::Ask => GithubCloudWritePolicy::Ask,
        },
        repo_policies: rules.repos,
        policy_revision: rules.revision,
        ..Default::default()
    })
}

async fn view<H: Host>(host: &H) -> Result<GithubCloudAccountView, HostError> {
    if host.cloud() {
        crate::cloud::account(host).await
    } else {
        local_view(host).await
    }
}

fn conflict() -> HostError {
    HostError::new(
        "conflict",
        "GitHub settings changed. Review the refreshed rules and try again.",
    )
}

async fn save_rules<H: Host>(
    host: &H,
    mut rules: Rules,
    raw: Option<Value>,
) -> Result<(), HostError> {
    rules.revision += 1;
    if !store::compare_put(host, RULES, raw, encode(&rules)?).await? {
        return Err(conflict());
    }
    Ok(())
}

pub(crate) async fn invalidate_local_grants<H: Host>(host: &H) -> Result<(), HostError> {
    let (rules, raw) = rules(host).await?;
    save_rules(host, rules, raw).await
}

pub(crate) async fn update_local_repo<H: Host>(
    host: &H,
    revision: u64,
    repo: GithubCloudRepoPolicy,
    delete: bool,
) -> Result<(), HostError> {
    let (mut rules, raw) = rules(host).await?;
    if revision != rules.revision {
        return Err(conflict());
    }
    rules.repos.retain(|item| {
        !item.owner.eq_ignore_ascii_case(&repo.owner) || !item.repo.eq_ignore_ascii_case(&repo.repo)
    });
    if !delete {
        rules.repos.push(repo);
    }
    rules
        .repos
        .sort_by_cached_key(|item| format!("{}/{}", item.owner, item.repo).to_ascii_lowercase());
    save_rules(host, rules, raw).await
}

pub(super) struct Access {
    policy: WritePolicy,
    revision: u64,
}

impl Access {
    fn grant(&self, cfg: &GithubConfig) -> Value {
        json!({"config": client::config_marker(cfg), "revision": self.revision})
    }

    pub(super) async fn remember<H: Host>(
        &self,
        host: &H,
        cfg: &GithubConfig,
        root: &str,
    ) -> Result<(), HostError> {
        if root.trim().is_empty() {
            return Err(HostError::new(
                "missing_thread",
                "A thread is required to remember approval.",
            ));
        }
        store::put_value(host, &format!("{GRANT_PREFIX}{root}"), self.grant(cfg)).await
    }

    pub(super) async fn authorization<H: Host>(
        &self,
        host: &H,
        cfg: &GithubConfig,
        root: &str,
    ) -> Result<Option<Basis>, HostError> {
        if self.policy == WritePolicy::FullAccess {
            return Ok(Some(Basis::CurrentFullAccess));
        }
        if !root.trim().is_empty()
            && store::get_value(host, &format!("{GRANT_PREFIX}{root}")).await?
                == Some(self.grant(cfg))
        {
            return Ok(Some(Basis::ThreadGrant));
        }
        Ok(None)
    }
}

fn effective(
    view: &GithubCloudAccountView,
    target: Option<(&str, &str)>,
) -> GithubCloudEffectivePolicy {
    match target {
        Some((owner, repo)) => {
            effective_cloud_policy(view.policy, &view.repo_policies, owner, repo)
        }
        None => GithubCloudEffectivePolicy {
            access: view.policy,
            ..Default::default()
        },
    }
}

fn check_branch(policy: &GithubCloudEffectivePolicy, branch: &str) -> Result<(), HostError> {
    github_branch_push_allowed(policy, branch).map_err(|code| {
        let message = match code {
            "protected_branch" => format!("Branch `{branch}` is protected by GitHub policy."),
            _ => format!("Branch `{branch}` does not match an allowed GitHub branch prefix."),
        };
        HostError::new(code, message)
    })
}

pub(super) fn access(
    view: &GithubCloudAccountView,
    target: Option<(&str, &str)>,
    branch: Option<&str>,
) -> Result<Access, HostError> {
    let effective = effective(view, target);
    let policy = match effective.access {
        GithubCloudWritePolicy::FullAccess => WritePolicy::FullAccess,
        GithubCloudWritePolicy::Ask => WritePolicy::Ask,
        GithubCloudWritePolicy::ReadOnly => {
            return Err(HostError::new(
                "github_read_only",
                "GitHub write access is read-only for this repository.",
            ));
        }
    };
    if let Some(branch) = branch {
        check_branch(&effective, branch)?;
    }
    Ok(Access {
        policy,
        revision: view.policy_revision,
    })
}

pub(crate) async fn validate_branch_policy<H: Host>(
    host: &H,
    owner: &str,
    repo: &str,
    branch: &str,
) -> Result<(), HostError> {
    check_branch(&effective(&view(host).await?, Some((owner, repo))), branch)
}

async fn implicit_target<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    view: &GithubCloudAccountView,
    target: Option<(&str, &str)>,
    merge: Option<u64>,
) -> Result<(), HostError> {
    let policy = effective(view, target);
    if policy.protected_branches.is_empty() && policy.allowed_branch_prefixes.is_empty() {
        return Ok(());
    }
    let Some((number, (owner, repo))) = merge.zip(target) else {
        return Err(HostError::new(
            "branch_required",
            "Specify a branch for file writes in a repository with branch rules.",
        ));
    };
    let path = format!("{}/pulls/{number}", url::repo_prefix(owner, repo)?);
    let pr = client::request_json(host, cfg, "GET", &path, None).await?;
    let branch = pr["base"]["ref"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            HostError::new(
                "missing_branch",
                "Cannot verify the target branch of this pull request.",
            )
        })?;
    check_branch(&policy, branch)
}

pub(super) async fn for_op<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    op: &WriteOp,
) -> Result<Access, HostError> {
    let view = view(host).await?;
    let (target, branch) = super::op_scope(op);
    let access = access(&view, target, branch)?;
    match op {
        WriteOp::PutFile { .. } if branch.is_none_or(str::is_empty) => {
            implicit_target(host, cfg, &view, target, None).await?
        }
        WriteOp::MergePr { args, .. } => {
            implicit_target(host, cfg, &view, target, Some(args.number)).await?
        }
        _ => {}
    }
    Ok(access)
}

pub(super) async fn direct<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    method: &str,
    input: &Value,
) -> Result<WritePolicy, HostError> {
    let view = view(host).await?;
    let target = input["owner"]
        .as_str()
        .zip(input["repo"].as_str())
        .filter(|_| method != "create_repo");
    let branch = match method {
        "create_branch" | "put_file" | "commit_files" => input["branch"].as_str(),
        _ => None,
    };
    let access = access(&view, target, branch)?;
    if method == "merge_pr" || (method == "put_file" && branch.is_none_or(str::is_empty)) {
        let merge = if method == "merge_pr" {
            input["number"].as_u64()
        } else {
            None
        };
        implicit_target(host, cfg, &view, target, merge).await?;
    }
    Ok(access.policy)
}
