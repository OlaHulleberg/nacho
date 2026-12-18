use super::{Host, ProjectInfo, run_git};
use crate::workspace::normalize_github_origin;
use nacho_contracts::exec::RepoHydration;
const MAX_BUNDLE_B64_BYTES: usize = 6 * 1024 * 1024;
const MAX_PATCH_BYTES: usize = 512 * 1024;
const GIT_PROBE_DELIM: &str = "___NACHO_GIT_DELIM___";

pub(super) async fn collect_git_hydration<H: Host>(
    host: &H,
    project: &ProjectInfo,
) -> Option<RepoHydration> {
    let root = &project.root_path;
    let probe_cmd = format!(
        "git rev-parse HEAD 2>/dev/null; printf '\\n{GIT_PROBE_DELIM}\\n'; \
         git rev-parse --abbrev-ref HEAD 2>/dev/null; printf '\\n{GIT_PROBE_DELIM}\\n'; \
         git remote get-url origin 2>/dev/null; printf '\\n{GIT_PROBE_DELIM}\\n'; \
         git rev-list --count @{{u}}..HEAD 2>/dev/null || echo 1; printf '\\n{GIT_PROBE_DELIM}\\n'; \
         git diff --binary HEAD 2>/dev/null"
    );
    let raw = run_git(host, root, &probe_cmd).await.ok()?;
    let truncated = raw.ends_with("... (truncated)");
    let sep = format!("\n{GIT_PROBE_DELIM}\n");
    let mut parts = raw.splitn(5, &sep);
    let commit = parts.next()?.trim().to_owned();
    if commit.is_empty() {
        return None;
    }
    let branch = parts
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let project_origin = project
        .remote_url
        .as_deref()
        .and_then(normalize_github_origin);
    let remote_url = parts
        .next()
        .map(str::trim)
        .and_then(normalize_github_origin)
        .or(project_origin);
    let ahead = parts
        .next()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(1);
    let patch_raw = parts.next().unwrap_or_default();
    let needs_bundle = remote_url.is_none() || ahead > 0 || truncated;
    let bundle_base64 = if needs_bundle {
        create_git_bundle(host, root).await
    } else {
        None
    };
    let patch = (!truncated && !patch_raw.is_empty() && patch_raw.len() <= MAX_PATCH_BYTES)
        .then(|| patch_raw.to_owned());
    Some(RepoHydration {
        remote_url,
        branch,
        commit: Some(commit),
        bundle_base64,
        patch,
        ..RepoHydration::default()
    })
}

async fn create_git_bundle<H: Host>(host: &H, root: &str) -> Option<String> {
    let cmd = "tmp=$(mktemp) && git bundle create \"$tmp\" HEAD >/dev/null 2>&1 && base64 -w0 \"$tmp\"; code=$?; rm -f \"$tmp\"; exit $code";
    let encoded = run_git(host, root, cmd).await.ok()?;
    let trimmed = encoded.trim();
    if trimmed.ends_with("... (truncated)")
        || trimmed.is_empty()
        || trimmed.len() > MAX_BUNDLE_B64_BYTES
    {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

#[test]
fn hydration_does_not_forward_origin_credentials() {
    assert_eq!(
        normalize_github_origin("https://github.com/org/repo.git").as_deref(),
        Some("https://github.com/org/repo.git")
    );
    assert_eq!(
        normalize_github_origin("git@github.com:org/repo.git").as_deref(),
        Some("https://github.com/org/repo.git")
    );
    assert_eq!(
        normalize_github_origin("ssh://git@github.com/org/repo").as_deref(),
        Some("https://github.com/org/repo.git")
    );
    assert!(normalize_github_origin("https://user:secret@github.com/org/repo.git").is_none());
    assert!(normalize_github_origin("https://github.com/org/repo?token=secret").is_none());
    assert!(normalize_github_origin("https://github.com.evil/org/repo").is_none());
    assert!(normalize_github_origin("http://github.com/org/repo").is_none());
}
