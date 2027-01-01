use crate::auth::extract_url_host;
use crate::crypto;
use crate::host::HostError;
use crate::manifest::{OFFICIAL_PUBLIC_KEY, OFFICIAL_REPO_ID, OFFICIAL_REPO_URL};
use crate::model::RepoSource;

const GITHUB_RAW_BASE: &str = "https://raw.githubusercontent.com";
const GITHUB_DEFAULT_BRANCH: &str = "main";
const MAX_SLUG_LEN: usize = 48;

pub(crate) fn normalize_repo_url(raw: &str) -> Result<String, HostError> {
    let without_fragment = raw.trim().split('#').next().unwrap_or_default();
    let trimmed = without_fragment.trim_end_matches('/');
    let resolved = github_raw_url(trimmed).unwrap_or_else(|| trimmed.to_owned());
    if strip_scheme(&resolved).is_none() {
        return Err(HostError::new(
            "invalid_url",
            "Repository URL must start with https:// or http://, or be a GitHub owner/repo.",
        ));
    }
    let base = resolved.strip_suffix("/index.json").unwrap_or(&resolved);
    Ok(base.trim_end_matches('/').to_owned())
}

pub(crate) fn is_direct_wasm_url(url: &str) -> bool {
    strip_scheme(url)
        .and_then(|rest| rest.split('?').next())
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(_, path)| path.to_ascii_lowercase().ends_with(".wasm"))
}

pub(crate) fn official_key(url: &str) -> Option<&'static str> {
    let host = extract_url_host(url)?;
    (Some(host) == extract_url_host(OFFICIAL_REPO_URL)).then_some(OFFICIAL_PUBLIC_KEY)
}

pub(crate) fn github_project_url(url: &str) -> Option<String> {
    let rest = strip_scheme(url)?;
    let path = rest
        .strip_prefix("github.com/")
        .or_else(|| rest.strip_prefix("raw.githubusercontent.com/"))?;
    let (owner, repo) = owner_and_repo(path)?;
    Some(format!("https://github.com/{owner}/{repo}"))
}

pub(crate) fn derive_repo_id(url: &str, existing: &[RepoSource]) -> String {
    let location = strip_scheme(url).unwrap_or(url);
    let slug = slugify(location);
    let hash = crypto::sha256_hex(url.as_bytes());
    let hashed = |len: usize| format!("{slug}-{}", &hash[..len]);
    let taken =
        |id: &String| id == OFFICIAL_REPO_ID || existing.iter().any(|source| source.id == *id);
    let preferred = if location.contains('/') {
        hashed(8)
    } else {
        slug.clone()
    };
    [preferred, hashed(8), hashed(16)]
        .into_iter()
        .find(|id| !taken(id))
        .unwrap_or_else(|| hashed(64))
}

fn strip_scheme(url: &str) -> Option<&str> {
    url.strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
}

fn slugify(location: &str) -> String {
    let mapped: String = location
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(MAX_SLUG_LEN)
        .collect();
    let clean = mapped.trim_matches('-');
    if clean.is_empty() {
        "repo".to_owned()
    } else {
        clean.to_owned()
    }
}

fn github_raw_url(input: &str) -> Option<String> {
    let path = github_path(input)?.split('?').next()?;
    let (owner, repo) = owner_and_repo(path)?;
    let mut tail = path.split('/').skip(2);
    let location = match tail.next() {
        None => GITHUB_DEFAULT_BRANCH.to_owned(),
        Some("tree" | "blob" | "raw") => tail.collect::<Vec<_>>().join("/"),
        Some(_) => return None,
    };
    (!location.is_empty()).then(|| format!("{GITHUB_RAW_BASE}/{owner}/{repo}/{location}"))
}

fn github_path(input: &str) -> Option<&str> {
    let scheme_less = strip_scheme(input);
    let location = scheme_less.unwrap_or(input);
    let location = location.strip_prefix("www.").unwrap_or(location);
    if let Some(path) = location.strip_prefix("github.com/") {
        return Some(path);
    }
    let shorthand = scheme_less.is_none() && input.split('/').count() == 2;
    shorthand.then_some(input)
}

fn owner_and_repo(path: &str) -> Option<(&str, &str)> {
    let mut segments = path.split('/');
    let owner = segments.next()?;
    let repo = segments.next()?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    let owner_valid = !owner.is_empty()
        && owner
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-');
    let repo_valid = !matches!(repo, "" | "." | "..")
        && repo
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'));
    (owner_valid && repo_valid).then_some((owner, repo))
}
