use super::{Host, ProjectInfo, run_git};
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
    if raw.ends_with("... (truncated)") {
        return None;
    }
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
    let remote_url = parts
        .next()
        .map(str::trim)
        .filter(|s| shareable_origin(s))
        .map(str::to_owned);
    let ahead = parts
        .next()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(1);
    let patch_raw = parts.next().unwrap_or_default();
    let needs_bundle = remote_url.is_none() || ahead > 0;
    let bundle_base64 = if needs_bundle {
        create_git_bundle(host, root).await
    } else {
        None
    };
    let patch =
        (!patch_raw.is_empty() && patch_raw.len() <= MAX_PATCH_BYTES).then(|| patch_raw.to_owned());
    if needs_bundle && bundle_base64.is_none() {
        return None;
    }
    Some(RepoHydration {
        remote_url,
        branch,
        commit: Some(commit),
        bundle_base64,
        patch,
        ..RepoHydration::default()
    })
}

fn shareable_origin(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://")) && !url.contains(['@', '?', '#'])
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
    assert!(shareable_origin("https://example.test/org/repo.git"));
    assert!(!shareable_origin(
        "https://user:secret@example.test/org/repo.git"
    ));
    assert!(!shareable_origin(
        "https://example.test/org/repo?token=secret"
    ));
}
