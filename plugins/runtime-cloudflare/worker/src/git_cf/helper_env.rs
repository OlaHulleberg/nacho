use std::collections::BTreeMap;

pub(super) const HELPER_VERSION: &str = "3";

fn proxy_base(remote_url: &str, owner: &str, repo: &str) -> String {
    let trimmed = remote_url.trim_end_matches('/');
    let suffix = format!("/{owner}/{repo}.git");
    trimmed
        .strip_suffix(&suffix)
        .map_or_else(|| trimmed.to_owned(), str::to_owned)
}

pub(super) fn helper_env(
    remote_url: &str,
    owner: &str,
    repo: &str,
    capability: String,
) -> BTreeMap<String, String> {
    let path = format!("/tmp/nacho-git/{HELPER_VERSION}/git_access.py");
    let hooks = format!("/tmp/nacho-git/{HELPER_VERSION}/hooks");
    let config = format!("/tmp/nacho-git/{HELPER_VERSION}/gitconfig");
    let base = proxy_base(remote_url, owner, repo);
    let mut env = BTreeMap::new();
    env.insert("NACHO_GIT_CAPABILITY".to_owned(), capability);
    env.insert("NACHO_GIT_REMOTE_URL".to_owned(), remote_url.to_owned());
    env.insert("NACHO_GIT_PROXY_BASE".to_owned(), base.clone());
    env.insert(
        "NACHO_GIT_HELPER_VERSION".to_owned(),
        HELPER_VERSION.to_owned(),
    );
    env.insert("NACHO_GIT_HELPER_PATH".to_owned(), path.clone());
    env.insert("GIT_CONFIG_SYSTEM".to_owned(), config);
    env.insert("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned());
    let proxy_url = format!("{base}/");
    let instead_of = format!("url.{proxy_url}.insteadOf");
    let mut entries: Vec<(String, String)> = vec![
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
        ("core.hooksPath".to_owned(), hooks),
    ];
    for candidate in [
        "https://github.com/",
        "https://www.github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ] {
        entries.push((instead_of.clone(), candidate.to_owned()));
    }
    env.insert("GIT_CONFIG_COUNT".to_owned(), entries.len().to_string());
    for (index, (key, value)) in entries.into_iter().enumerate() {
        env.insert(format!("GIT_CONFIG_KEY_{index}"), key);
        env.insert(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    env
}
