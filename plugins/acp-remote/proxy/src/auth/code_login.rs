use nacho_contracts::acp_remote::AcpCodeLoginSpec;
use reqwest::Url;

use crate::auth_parse::strip_ansi;

pub(super) fn authorization_url(output: &str, spec: &AcpCodeLoginSpec) -> Option<String> {
    let clean = strip_ansi(output);
    clean
        .split_inclusive(char::is_whitespace)
        .filter(|s| s.ends_with(char::is_whitespace))
        .map(str::trim)
        .find(|s| matches_endpoint(s, spec))
        .map(str::to_owned)
}

fn matches_endpoint(raw: &str, spec: &AcpCodeLoginSpec) -> bool {
    let Some((endpoint, _)) = raw.split_once('?') else {
        return false;
    };
    if endpoint != spec.authorization_endpoint {
        return false;
    }
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    let unique = |key: &str| {
        let mut values = url.query_pairs().filter(|(k, _)| k == key);
        let (_, value) = values.next()?;
        values.next().is_none().then(|| value.into_owned())
    };
    url.scheme() == "https"
        && url.fragment().is_none()
        && unique("redirect_uri").as_deref() == Some(&spec.redirect_uri)
        && unique("response_type").as_deref() == Some("code")
        && unique("state").is_some_and(|s| !s.is_empty() && !s.contains(char::is_whitespace))
}

pub(super) fn valid_code(code: &str) -> bool {
    (1..=2048).contains(&code.len())
        && code
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._~/-".contains(&c))
}

