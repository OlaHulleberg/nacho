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
    if endpoint != spec.authorization_endpoint || !endpoint.starts_with("https://") {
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
    url.fragment().is_none()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_complete_cli_links_for_the_configured_redirect() {
        let spec = AcpCodeLoginSpec {
            authorization_endpoint: "https://login.example/auth".into(),
            redirect_uri: "https://agent.example/finish".into(),
        };
        let url = "https://login.example/auth?state=abc&response_type=code&redirect_uri=https%3A%2F%2Fagent.example%2Ffinish";
        let output = format!("https://help.example\n{url}\n");
        assert_eq!(authorization_url(&output, &spec).as_deref(), Some(url));
        assert_eq!(authorization_url(url, &spec), None);
        for bad in [
            output.replace("agent.example", "attacker.example"),
            output.replace("login.example", "login.example@other.example"),
            output.replace("state=", "state=extra&state="),
            output.replace("response_type=code", "response_type=token"),
        ] {
            assert_eq!(authorization_url(&bad, &spec), None);
        }
        assert!(valid_code("4/abc_D-E.f~g"));
        assert!(!valid_code("a\nb"));
        assert!(!valid_code("http://localhost:1234/callback?code=x"));
    }
}
