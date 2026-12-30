use nacho_contracts::github::{
    GithubCloudEffectivePolicy, GithubCloudRepoPolicy, GithubCloudWritePolicy,
};

pub fn validate_github_repo_policy(policy: &GithubCloudRepoPolicy) -> Result<(), String> {
    let segment_ok = |value: &str| {
        !value.is_empty()
            && value != "."
            && value != ".."
            && value
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    };
    if !segment_ok(&policy.owner) || !segment_ok(&policy.repo) {
        return Err("invalid_repository".to_owned());
    }
    validate_branch_patterns(&policy.protected_branches)?;
    for prefix in &policy.allowed_branch_prefixes {
        if prefix.trim().is_empty()
            || prefix.len() > 256
            || prefix
                .chars()
                .any(|ch| ch.is_control() || ch.is_whitespace() || ch == '\\')
            || prefix.starts_with('/')
            || prefix
                .trim_end_matches('/')
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
        {
            return Err("invalid_branch_prefix".to_owned());
        }
    }
    Ok(())
}

fn validate_branch_patterns(branches: &[String]) -> Result<(), String> {
    for branch in branches {
        let trimmed = branch.trim();
        if trimmed.is_empty()
            || trimmed.len() > 256
            || trimmed
                .chars()
                .any(|ch| ch.is_control() || ch.is_whitespace() || ch == '\\')
            || trimmed.starts_with('/')
            || trimmed
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
        {
            return Err("invalid_protected_branch".to_owned());
        }
    }
    Ok(())
}

pub fn effective_cloud_policy(
    default: GithubCloudWritePolicy,
    repos: &[GithubCloudRepoPolicy],
    owner: &str,
    repo: &str,
) -> GithubCloudEffectivePolicy {
    let override_policy = repos.iter().find(|item| {
        item.owner.eq_ignore_ascii_case(owner) && item.repo.eq_ignore_ascii_case(repo)
    });
    match override_policy {
        Some(policy) => GithubCloudEffectivePolicy {
            access: policy.access.unwrap_or(default),
            protected_branches: policy.protected_branches.clone(),
            allowed_branch_prefixes: policy.allowed_branch_prefixes.clone(),
            allow_tags: policy.allow_tags,
            allow_delete: policy.allow_delete,
        },
        None => GithubCloudEffectivePolicy {
            access: default,
            allow_tags: true,
            allow_delete: true,
            ..Default::default()
        },
    }
}

pub fn github_branch_push_allowed(
    policy: &GithubCloudEffectivePolicy,
    branch: &str,
) -> Result<(), &'static str> {
    if policy
        .protected_branches
        .iter()
        .any(|protected| protected == branch)
    {
        return Err("protected_branch");
    }
    if !policy.allowed_branch_prefixes.is_empty()
        && !policy
            .allowed_branch_prefixes
            .iter()
            .any(|prefix| branch.starts_with(prefix))
    {
        return Err("branch_prefix_not_allowed");
    }
    Ok(())
}

use nacho_contracts::permissions::{
    AllowlistValue, Grants, PermissionEnforcement, PermissionKind as K, PermissionOption,
    PermissionValue as V, RegisterPermissionReq, allowlist_contains_ci, denylist_contains_ci,
    prefix_allowlist_allows,
};

type Definition = (&'static str, &'static str, K, V, V);

fn definitions() -> [Definition; 7] {
    let all = V::Allowlist(AllowlistValue::Unrestricted);
    let none = V::Allowlist(AllowlistValue::List(Default::default()));
    [
        (
            "access",
            "Access",
            K::Enum,
            V::Enum("full_access".into()),
            V::Enum("disabled".into()),
        ),
        (
            "repos",
            "Repositories",
            K::Allowlist,
            all.clone(),
            none.clone(),
        ),
        (
            "protected_branches",
            "Protected branches",
            K::Denylist,
            V::Denylist(Default::default()),
            V::Denylist(["main".into(), "master".into()].into()),
        ),
        (
            "allowed_branch_prefixes",
            "Allowed branch prefixes",
            K::Allowlist,
            all,
            none,
        ),
        (
            "allow_tags",
            "Allow tags",
            K::Bool,
            V::Bool(true),
            V::Bool(false),
        ),
        (
            "allow_delete",
            "Allow deletion",
            K::Bool,
            V::Bool(true),
            V::Bool(false),
        ),
        (
            "webhooks",
            "Webhooks",
            K::Bool,
            V::Bool(true),
            V::Bool(false),
        ),
    ]
}

pub fn registrations(plugin: &str) -> Vec<RegisterPermissionReq> {
    definitions()
        .into_iter()
        .enumerate()
        .map(|(order, (key, label, kind, default, isolated))| {
            let mut r = RegisterPermissionReq::tool_gate(
                plugin,
                "GitHub",
                &format!("github.{key}"),
                label,
                order as i32,
            );
            r.spec.enforcement = PermissionEnforcement::Authority;
            r.spec.kind = kind;
            r.spec.default_value = default;
            r.spec.isolated_default = Some(isolated);
            if kind == K::Enum {
                r.spec.options = ["disabled", "read_only", "ask", "full_access"]
                    .into_iter()
                    .map(|v| PermissionOption {
                        value: v.into(),
                        label: v.replace('_', " "),
                        description: String::new(),
                    })
                    .collect();
            }
            r
        })
        .collect()
}

pub fn repo_allowed(list: &AllowlistValue, owner: &str, repo: &str) -> bool {
    !owner.is_empty() && !repo.is_empty() && allowlist_contains_ci(list, &format!("{owner}/{repo}"))
}

pub fn require_access(
    grants: &Grants,
    repo: Option<(&str, &str)>,
    write: bool,
) -> Result<(), &'static str> {
    match grants.get("github.access") {
        Some(V::Enum(v)) if matches!(v.as_str(), "ask" | "full_access") => {}
        Some(V::Enum(v)) if v == "read_only" => {
            if write {
                return Err("github_read_only");
            }
        }
        _ => return Err("github_disabled"),
    }
    match (grants.get("github.repos"), repo) {
        (Some(V::Allowlist(AllowlistValue::Unrestricted)), _) => Ok(()),
        (Some(V::Allowlist(list)), Some((owner, name))) if repo_allowed(list, owner, name) => {
            Ok(())
        }
        _ => Err("github_path_not_allowed"),
    }
}

pub fn branches_unrestricted(grants: &Grants) -> bool {
    matches!(grants.get("github.protected_branches"), Some(V::Denylist(items)) if items.is_empty())
        && matches!(
            grants.get("github.allowed_branch_prefixes"),
            Some(V::Allowlist(AllowlistValue::Unrestricted))
        )
}

pub fn refs_unrestricted(grants: &Grants) -> bool {
    branches_unrestricted(grants)
        && grants.get("github.allow_tags") == Some(&V::Bool(true))
        && grants.get("github.allow_delete") == Some(&V::Bool(true))
}

pub fn require_ref(grants: &Grants, name: &str, delete: bool) -> Result<(), &'static str> {
    if delete && grants.get("github.allow_delete") != Some(&V::Bool(true)) {
        return Err("ref_delete_denied");
    }
    if name.starts_with("refs/tags/") {
        return if grants.get("github.allow_tags") == Some(&V::Bool(true)) {
            Ok(())
        } else {
            Err("tag_push_denied")
        };
    }
    let branch = name.strip_prefix("refs/heads/").ok_or("invalid_ref")?;
    if !matches!(grants.get("github.protected_branches"),Some(V::Denylist(items)) if !denylist_contains_ci(items,branch))
    {
        return Err("protected_branch");
    }
    if !matches!(grants.get("github.allowed_branch_prefixes"),Some(V::Allowlist(list)) if prefix_allowlist_allows(list,branch))
    {
        return Err("branch_prefix_not_allowed");
    }
    Ok(())
}
