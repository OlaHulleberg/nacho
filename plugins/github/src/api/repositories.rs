use nacho_contracts::github::{
    GithubAuthorityDeleteRepoPolicyReq, GithubAuthoritySetRepoPolicyReq, GithubCloudAccountView,
    GithubCloudRepoPolicy, GithubCloudWritePolicy,
};
use nacho_contracts::services;
use nacho_contracts::ui::UiActionRes;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

use crate::host::{Host, HostError, decode, encode};
use crate::policy_rules::validate_github_repo_policy;
use crate::{cloud, write};

#[derive(Deserialize)]
struct Form {
    expected_policy_revision: u64,
    expected_generation: u64,
    form_id: String,
    #[serde(default)]
    repository: Option<String>,
    #[serde(default)]
    access: Option<GithubCloudWritePolicy>,
    #[serde(default)]
    fields: BTreeMap<String, String>,
}

fn invalid(message: &str) -> HostError {
    HostError::new("invalid_argument", message)
}

impl Form {
    fn field(&self, name: &str) -> Option<&str> {
        self.fields
            .get(&format!("{}-{name}", self.form_id))
            .map(|v| v.trim())
    }

    fn branches(&self, name: &str, fallback: Vec<String>) -> Vec<String> {
        let Some(field) = self.field(name) else {
            return fallback;
        };
        field
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    }

    fn policy(
        &self,
        view: &GithubCloudAccountView,
        delete: bool,
    ) -> Result<GithubCloudRepoPolicy, HostError> {
        if view.policy_revision != self.expected_policy_revision
            || view.credential_generation != self.expected_generation
        {
            return Err(HostError::new(
                "conflict",
                "GitHub settings changed. Review the refreshed rules and try again.",
            ));
        }
        let name = self
            .repository
            .as_deref()
            .or_else(|| self.field("repository"))
            .unwrap_or_default();
        let (owner, repo) = name
            .split_once('/')
            .ok_or_else(|| invalid("Enter a repository as owner/repository."))?;
        let existing = view
            .repo_policies
            .iter()
            .find(|p| p.owner.eq_ignore_ascii_case(owner) && p.repo.eq_ignore_ascii_case(repo));
        if existing.is_some() && self.repository.is_none() {
            return Err(invalid(
                "This repository already has a rule. Expand it to edit access.",
            ));
        }
        if existing.is_none() && (delete || self.repository.is_some()) {
            return Err(invalid("This repository rule no longer exists."));
        }
        let mut rule = existing.cloned().unwrap_or_else(|| GithubCloudRepoPolicy {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            ..Default::default()
        });
        if !delete {
            rule.access = Some(
                self.access
                    .ok_or_else(|| invalid("Choose an access level."))?,
            );
            rule.protected_branches = self.branches("protected", rule.protected_branches);
            rule.allowed_branch_prefixes = self.branches("prefixes", rule.allowed_branch_prefixes);
        }
        validate_github_repo_policy(&rule).map_err(|code| {
            invalid(match code.as_str() {
                "invalid_protected_branch" => {
                    "Use comma-separated branch names, such as main, release."
                }
                "invalid_branch_prefix" => {
                    "Use comma-separated branch prefixes, such as feat/, fix/."
                }
                _ => "Enter a valid owner/repository without a URL or extra slashes.",
            })
        })?;
        Ok(rule)
    }

    fn cloud_body(&self, rule: GithubCloudRepoPolicy, delete: bool) -> Result<Value, HostError> {
        if delete {
            encode(&GithubAuthorityDeleteRepoPolicyReq {
                owner: rule.owner,
                repo: rule.repo,
                expected_generation: Some(self.expected_generation),
                expected_policy_revision: self.expected_policy_revision,
            })
        } else {
            encode(&GithubAuthoritySetRepoPolicyReq {
                repo_policy: rule,
                expected_generation: Some(self.expected_generation),
                expected_policy_revision: self.expected_policy_revision,
            })
        }
    }
}

async fn cloud_update<H: Host>(host: &H, form: &Form, delete: bool) -> Result<(), HostError> {
    let view = super::cloud_settings_view(host).await?;
    let body = form.cloud_body(form.policy(&view, delete)?, delete)?;
    if host.cloud() {
        let method = if delete {
            "delete_repo_policy"
        } else {
            "set_repo_policy"
        };
        host.call(services::GITHUB_AUTHORITY, method, body).await?;
    } else {
        let action = if delete {
            "delete-repo-policy"
        } else {
            "set-repo-policy"
        };
        super::cloud_settings(host, action, body).await?;
    }
    Ok(())
}

async fn submit<H: Host>(host: &H, action: &str, input: Value) -> Result<(), HostError> {
    let form: Form = decode(input)
        .map_err(|_| invalid("The repository form is out of date. Reopen GitHub settings."))?;
    let delete = action.ends_with("delete_repo_policy");
    if action.starts_with("cloud_") {
        cloud_update(host, &form, delete).await
    } else if host.cloud() {
        Err(invalid("Device rules can only be edited on the device."))
    } else {
        let view = write::policy::local_view(host).await?;
        let rule = form.policy(&view, delete)?;
        write::policy::update_local_repo(host, view.policy_revision, rule, delete).await
    }
}

pub(super) async fn action<H: Host>(
    host: &H,
    action: &str,
    payload: Value,
) -> Result<UiActionRes, HostError> {
    let result = submit(host, action, payload).await;
    if action.starts_with("cloud_") {
        cloud::emit_invalidation(host).await;
    }
    write::emit_state_ui(host).await;
    let message = if action.ends_with("delete_repo_policy") {
        "Repository rule removed. The default now applies."
    } else {
        "Repository rule saved. Previous thread approvals were cleared."
    };
    match result {
        Ok(()) => Ok(UiActionRes {
            ok: true,
            message: Some(message.to_owned()),
            data: Value::Null,
        }),
        Err(err) => Ok(super::failed(&err.message)),
    }
}
