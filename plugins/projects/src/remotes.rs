use nacho_contracts::projects::GitStatusReq;
use nacho_contracts::services;

use crate::host::{Host, call_json};

pub(crate) async fn origin_url(host: &impl Host, root: &str) -> Option<String> {
    let request = GitStatusReq { root: root.into() };
    let url: Option<String> = call_json(host, services::GIT_LOCAL, "origin_url", &request)
        .await
        .ok()?;
    normalize_remote_url(&url?)
}

pub(crate) fn normalize_remote_url(input: &str) -> Option<String> {
    let raw = input.trim().split(['?', '#']).next()?;
    let (authority, path) = match raw.split_once("://") {
        Some((scheme, rest))
            if matches!(
                scheme.to_ascii_lowercase().as_str(),
                "ssh" | "https" | "http" | "git"
            ) =>
        {
            rest.split_once('/')?
        }
        Some(_) => return None,
        None => raw.split_once(':')?,
    };
    let host = authority.rsplit('@').next()?.to_ascii_lowercase();
    if host.is_empty() || host.contains(['/', '\\']) || host.contains(char::is_whitespace) {
        return None;
    }
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if path.is_empty() || path.contains(['@', '\\']) || path.contains(char::is_control) {
        return None;
    }
    Some(format!("https://{host}/{path}"))
}

pub(crate) fn normalize_repo_input(input: &str) -> Option<String> {
    let raw = input.trim();
    let path = [
        "https://github.com/",
        "github.com/",
        "www.github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ]
    .iter()
    .find_map(|prefix| raw.strip_prefix(prefix))
    .unwrap_or(raw);
    let (owner, repo) = path.split_once('/')?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    let valid = |segment: &str| {
        !matches!(segment, "" | "." | "..")
            && segment.len() <= 100
            && segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    (valid(owner) && valid(repo)).then(|| format!("https://github.com/{owner}/{repo}"))
}
