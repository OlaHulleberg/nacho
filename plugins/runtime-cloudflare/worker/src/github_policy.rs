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
            || prefix.chars().any(|ch| ch.is_control() || ch.is_whitespace() || ch == '\\')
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
            || trimmed.chars().any(|ch| ch.is_control() || ch.is_whitespace() || ch == '\\')
            || trimmed.starts_with('/')
            || trimmed.split('/').any(|part| part.is_empty() || part == "." || part == "..")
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
            ..Default::default()
        },
    }
}

#[cfg(target_arch = "wasm32")]
pub fn github_branch_push_allowed(policy: &GithubCloudEffectivePolicy, branch: &str) -> Result<(), &'static str> {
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
