use std::collections::BTreeMap;

pub(super) const HELPER_VERSION: &str = "2";

pub(super) fn helper_env(
    remote_url: &str,
    owner: &str,
    repo: &str,
    capability: String,
) -> BTreeMap<String, String> {
    let path = format!("/tmp/nacho-git/{HELPER_VERSION}/git_access.py");
    let hooks = format!("/tmp/nacho-git/{HELPER_VERSION}/hooks");
    let mut env = BTreeMap::new();
    env.insert("NACHO_GIT_CAPABILITY".to_owned(), capability);
    env.insert("NACHO_GIT_REMOTE_URL".to_owned(), remote_url.to_owned());
    env.insert(
        "NACHO_GIT_HELPER_VERSION".to_owned(),
        HELPER_VERSION.to_owned(),
    );
    env.insert("NACHO_GIT_HELPER_PATH".to_owned(), path.clone());
    env.insert("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned());
    let instead_of = format!("url.{remote_url}.insteadOf");
    let mut entries: Vec<(String, String)> = vec![
        (
            format!("credential.{remote_url}.helper"),
            format!("!python3 {path} credential"),
        ),
        (
            format!("credential.{remote_url}.useHttpPath"),
            "true".to_owned(),
        ),
        (
            format!("http.{remote_url}.followRedirects"),
            "false".to_owned(),
        ),
        ("core.hooksPath".to_owned(), hooks),
    ];
    for candidate in [
        format!("https://github.com/{owner}/{repo}.git"),
        format!("https://github.com/{owner}/{repo}"),
        format!("git@github.com:{owner}/{repo}.git"),
        format!("git@github.com:{owner}/{repo}"),
        format!("ssh://git@github.com/{owner}/{repo}.git"),
        format!("ssh://git@github.com/{owner}/{repo}"),
    ] {
        entries.push((instead_of.clone(), candidate));
    }
    env.insert("GIT_CONFIG_COUNT".to_owned(), entries.len().to_string());
    for (index, (key, value)) in entries.into_iter().enumerate() {
        env.insert(format!("GIT_CONFIG_KEY_{index}"), key);
        env.insert(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    env
}
