use std::collections::BTreeMap;

use nacho_contracts::github::{GithubRuntimeAuthRes, NACHO_COAUTHOR_TRAILER};

pub(super) const HELPER_VERSION: &str = "9";

fn config_entries(proxy_base: &str, path: &str) -> Vec<(String, String)> {
    let proxy_url = format!("{proxy_base}/");
    let instead_of = format!("url.{proxy_url}.insteadOf");
    let mut entries = vec![
        (
            format!("credential.{proxy_url}.helper"),
            format!("!python3 {path} credential"),
        ),
        (
            format!("credential.{proxy_url}.useHttpPath"),
            "true".to_owned(),
        ),
        (
            format!("http.{proxy_url}.followRedirects"),
            "false".to_owned(),
        ),
        ("init.defaultBranch".to_owned(), "main".to_owned()),
    ];
    for candidate in [
        "https://github.com/",
        "https://www.github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ] {
        entries.push((instead_of.clone(), candidate.to_owned()));
    }
    entries
}

fn apply_git_identity(env: &mut BTreeMap<String, String>, auth: Option<&GithubRuntimeAuthRes>) {
    let Some(auth) = auth else {
        return;
    };
    if !auth.git_name.trim().is_empty() {
        env.insert(
            "NACHO_GIT_USER_NAME".to_owned(),
            auth.git_name.trim().to_owned(),
        );
    }
    if !auth.git_email.trim().is_empty() {
        env.insert(
            "NACHO_GIT_USER_EMAIL".to_owned(),
            auth.git_email.trim().to_owned(),
        );
    }
    if auth.coauthor_commits {
        env.insert(
            "NACHO_GIT_COAUTHOR_TRAILER".to_owned(),
            NACHO_COAUTHOR_TRAILER.to_owned(),
        );
    }
}

fn gh_repo_from_canonical_url(url: &str) -> Option<String> {
    let path = url.strip_prefix("https://github.com/")?;
    let path = path
        .strip_suffix(".git")
        .unwrap_or(path)
        .trim_end_matches('/');
    let (owner, repo) = path.split_once('/')?;
    if owner.is_empty()
        || repo.is_empty()
        || repo.contains('/')
        || matches!(owner, "." | "..")
        || matches!(repo, "." | "..")
    {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

fn apply_gh_env(
    env: &mut BTreeMap<String, String>,
    proxy_base: &str,
    canonical_url: Option<&str>,
    capability: &str,
    auth: Option<&GithubRuntimeAuthRes>,
) {
    let gh_enabled=auth.is_some_and(|item|item.connected)&&!capability.is_empty();
    if !gh_enabled {
        return;
    }
    if let Some(repo) = canonical_url.and_then(gh_repo_from_canonical_url) {
        env.insert("NACHO_GH_FALLBACK_REPO".to_owned(), repo);
    }
    env.insert("GH_TOKEN".to_owned(), capability.to_owned());
    env.insert(
        "GH_CONFIG_DIR".to_owned(),
        "/tmp/nacho-gh/config".to_owned(),
    );
    env.insert("GH_HOST".to_owned(), "github.com".to_owned());
    env.insert("GH_PROMPT_DISABLED".to_owned(), "1".to_owned());
    env.insert("GH_NO_UPDATE_NOTIFIER".to_owned(), "1".to_owned());
    env.insert("GH_NO_EXTENSION_UPDATE_NOTIFIER".to_owned(), "1".to_owned());
    env.insert("GH_TELEMETRY".to_owned(), "false".to_owned());
    env.insert(
        "NACHO_GH_PROXY_BASE".to_owned(),
        proxy_base.replace("/git/v1/", "/gh/v1/"),
    );
}

fn apply_git_config(env: &mut BTreeMap<String, String>, entries: Vec<(String, String)>) {
    env.insert("GIT_CONFIG_COUNT".to_owned(), entries.len().to_string());
    for (index, (key, value)) in entries.into_iter().enumerate() {
        env.insert(format!("GIT_CONFIG_KEY_{index}"), key);
        env.insert(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
}

pub(super) fn helper_env(
    remote_url: Option<&str>,
    proxy_base: &str,
    canonical_url: Option<&str>,
    capability: String,
    auth: Option<&GithubRuntimeAuthRes>,
) -> BTreeMap<String, String> {
    let path = format!("/tmp/nacho-git/{HELPER_VERSION}/git_access.py");
    let config = format!("/tmp/nacho-git/{HELPER_VERSION}/gitconfig");
    let mut env = BTreeMap::new();
    env.insert("NACHO_GIT_CAPABILITY".to_owned(), capability.clone());
    if let Some(remote_url) = remote_url {
        env.insert("NACHO_GIT_REMOTE_URL".to_owned(), remote_url.to_owned());
    }
    if let Some(canonical_url) = canonical_url {
        env.insert(
            "NACHO_GIT_CANONICAL_URL".to_owned(),
            canonical_url.to_owned(),
        );
    }
    env.insert("NACHO_GIT_PROXY_BASE".to_owned(), proxy_base.to_owned());
    env.insert(
        "NACHO_GIT_HELPER_VERSION".to_owned(),
        HELPER_VERSION.to_owned(),
    );
    env.insert("NACHO_GIT_HELPER_PATH".to_owned(), path.clone());
    env.insert("GIT_CONFIG_SYSTEM".to_owned(), config);
    env.insert("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned());
    let entries = config_entries(proxy_base, &path);
    apply_git_config(&mut env, entries);
    apply_git_identity(&mut env, auth);
    apply_gh_env(&mut env, proxy_base, canonical_url, &capability, auth);
    env
}
