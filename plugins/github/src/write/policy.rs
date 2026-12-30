use nacho_contracts::github::{
    GithubCloudAccountView, GithubCloudEffectivePolicy, GithubCloudWritePolicy, GithubConfig,
};

use nacho_contracts::workspace_git::WorkspaceGitAuthorizationBasis as Basis;

use serde_json::{Value, json};

use super::WriteOp;
use crate::client;
use crate::host::{Host, HostError};
use crate::policy_rules::{effective_cloud_policy, github_branch_push_allowed};
use crate::{store, url};
use nacho_contracts::permissions::Grants;

const GRANT_PREFIX: &str = "thread_grant:";

async fn matching_view<H: Host>(
    host: &H,
    cfg: &GithubConfig,
) -> Result<GithubCloudAccountView, HostError> {
    let view = crate::cloud::account(host).await?;
    if !view.connected
        || cfg.account != view.account
        || Some(view.credential_generation) != cfg.credential_generation
        || Some(view.policy_revision) != cfg.policy_revision
    {
        return Err(HostError::new(
            "conflict",
            "GitHub settings changed. Review the settings and try again.",
        ));
    }
    Ok(view)
}

pub(super) struct Access {
    policy: GithubCloudWritePolicy,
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
        if self.policy == GithubCloudWritePolicy::FullAccess {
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
    let policy = effective.access;
    if policy == GithubCloudWritePolicy::ReadOnly {
        return Err(HostError::new(
            "github_read_only",
            "GitHub write access is read-only for this repository.",
        ));
    }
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
    check_branch(
        &effective(&crate::cloud::account(host).await?, Some((owner, repo))),
        branch,
    )
}

async fn implicit_target<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    policy: GithubCloudEffectivePolicy,
    grants: Option<&Grants>,
    merge: Option<(u64, (&str, &str))>,
) -> Result<(), HostError> {
    if policy.protected_branches.is_empty()
        && policy.allowed_branch_prefixes.is_empty()
        && grants.is_none_or(|g| merge.is_none() && crate::policy_rules::branches_unrestricted(g))
    {
        return Ok(());
    }
    let Some((number, (owner, repo))) = merge else {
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
    if let Some(grants) = grants {
        crate::policy_rules::require_ref(grants, &format!("refs/heads/{branch}"), false)
            .map_err(|code| HostError::new(code, code))?;
    }
    check_branch(&policy, branch)
}

pub(super) async fn for_op<H: Host>(
    host: &H,
    cfg: &GithubConfig,
    op: &WriteOp,
    session: &str,
) -> Result<Access, HostError> {
    let view = matching_view(host, cfg).await?;
    if matches!(op, WriteOp::Listener { plan, .. } if crate::tools::listener_cleanup(plan)) {
        return Ok(Access {
            policy: GithubCloudWritePolicy::FullAccess,
            revision: view.policy_revision,
        });
    }
    let (target, branch) = super::op_scope(op);
    let mut access = access(&view, target, branch)?;
    let grants = crate::tools::grants(host, session).await?;
    crate::policy_rules::require_access(&grants, target, true)
        .map_err(|code| HostError::new(code, code))?;
    if matches!(op, WriteOp::Listener { .. })
        && grants.get("github.webhooks")
            != Some(&nacho_contracts::permissions::PermissionValue::Bool(true))
    {
        return Err(HostError::new("github_disabled", "Webhooks disabled"));
    }
    if let Some(branch) = branch {
        crate::policy_rules::require_ref(&grants, &format!("refs/heads/{branch}"), false)
            .map_err(|code| HostError::new(code, code))?
    }
    if matches!(grants.get("github.access"),Some(nacho_contracts::permissions::PermissionValue::Enum(v)) if v=="ask")
    {
        access.policy = GithubCloudWritePolicy::Ask
    }
    match op {
        WriteOp::PutFile { .. } if branch.is_none_or(str::is_empty) => {
            implicit_target(host, cfg, effective(&view, target), Some(&grants), None).await?
        }
        WriteOp::MergePr { args, .. } => {
            implicit_target(
                host,
                cfg,
                effective(&view, target),
                Some(&grants),
                Some(args.number).zip(target),
            )
            .await?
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
    session: &str,
) -> Result<GithubCloudWritePolicy, HostError> {
    let view = matching_view(host, cfg).await?;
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
        let grants = crate::tools::grants(host, session).await?;
        let merge = if method == "merge_pr" {
            input["number"].as_u64()
        } else {
            None
        };
        implicit_target(
            host,
            cfg,
            effective(&view, target),
            Some(&grants),
            merge.zip(target),
        )
        .await?;
    }
    Ok(access.policy)
}
