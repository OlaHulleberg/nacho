use nacho_contracts::acp_remote::{AcpAuthState, AcpAuthStatus};
use serde_json::{Map, Value};

pub(crate) fn strip_ansi(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i = skip_escape(bytes, i + 1);
            continue;
        }
        let ch = input[i..].chars().next();
        match ch {
            Some(c) => {
                out.push(c);
                i += c.len_utf8();
            }
            None => break,
        }
    }
    out
}

fn skip_escape(bytes: &[u8], mut i: usize) -> usize {
    if i >= bytes.len() {
        return i;
    }
    match bytes[i] {
        b'[' => {
            i += 1;
            while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                i += 1;
            }
            (i + 1).min(bytes.len())
        }
        b']' => {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == 0x07 {
                    return i + 1;
                }
                if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                    return i + 2;
                }
                i += 1;
            }
            i
        }
        _ => (i + 1).min(bytes.len()),
    }
}

pub(crate) fn extract_url(text: &str) -> Option<String> {
    let clean = strip_ansi(text);
    for raw_token in clean.split_whitespace() {
        let trimmed = raw_token.trim_matches(|c: char| {
            matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'' | ',' | ';')
        });
        if let Some(url) = find_https_url(trimmed) {
            return Some(url);
        }
    }
    None
}

pub(crate) fn contains_http_scheme(text: &str) -> bool {
    text.split_once("://")
        .is_some_and(|(scheme, _)| scheme.ends_with("http") || scheme.ends_with("https"))
}

fn find_https_url(token: &str) -> Option<String> {
    let idx = token.find("://")?;
    let prefix = &token[..idx];
    let start = prefix.rfind("https")?;
    if &prefix[start..] != "https" {
        return None;
    }
    let url = token[start..].trim_end_matches(['.', ',', ')', ']', '>', '"', '\'']);
    (url.len() > 11).then(|| url.to_owned())
}

pub(crate) fn extract_device_code(text: &str) -> Option<String> {
    let clean = strip_ansi(text);
    for raw in clean.split_whitespace() {
        if contains_http_scheme(raw) {
            continue;
        }
        let token = raw.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
        if is_device_code_token(token) {
            return Some(token.to_owned());
        }
    }
    None
}

fn is_device_code_token(token: &str) -> bool {
    let Some((left, right)) = token.split_once('-') else {
        return false;
    };
    if right.contains('-') {
        return false;
    }
    let valid_len = (3..=6).contains(&left.len()) && (3..=6).contains(&right.len());
    let valid_chars = |part: &str| {
        part.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    };
    let has_digit_or_upper = left.bytes().any(|b| b.is_ascii_digit())
        || right.bytes().any(|b| b.is_ascii_digit())
        || (left.len() == 4 && right.len() == 4);
    valid_len && valid_chars(left) && valid_chars(right) && has_digit_or_upper
}

pub(crate) fn extract_identity(text: &str) -> Option<String> {
    let clean = strip_ansi(text);
    for token in clean.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| {
            matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'' | ',' | '.' | ';')
        });
        if let Some((user, domain)) = trimmed.split_once('@')
            && !user.is_empty()
            && domain.contains('.')
            && !trimmed.contains("://")
        {
            return Some(trimmed.to_owned());
        }
    }
    None
}

pub(crate) fn is_safe_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(crate) fn is_safe_env_name(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && (bytes[0].is_ascii_uppercase() || bytes[0] == b'_')
        && bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
}

pub(crate) fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

struct ParsedAuthStatus {
    state: AcpAuthState,
    identity: Option<String>,
    detail: Option<String>,
}

pub(crate) fn parse_cli_auth_status(
    harness_id: &str,
    out: &std::process::Output,
    checked_at_ms: Option<u64>,
) -> AcpAuthStatus {
    let stdout = strip_ansi(&String::from_utf8_lossy(&out.stdout));
    let stderr = strip_ansi(&String::from_utf8_lossy(&out.stderr));
    let trimmed_out = stdout.trim();
    let trimmed_err = stderr.trim();
    let parsed = parse_json_auth_status(trimmed_out, out.status.success())
        .or_else(|| {
            trimmed_out
                .is_empty()
                .then(|| parse_json_auth_status(trimmed_err, out.status.success()))
                .flatten()
        })
        .unwrap_or_else(|| parse_text_auth_status(trimmed_out, trimmed_err, out.status.success()));
    AcpAuthStatus {
        harness_id: harness_id.to_owned(),
        host_id: String::new(),
        state: parsed.state,
        identity: parsed.identity,
        detail: parsed.detail,
        checked_at_ms,
    }
}

fn parse_json_auth_status(trimmed: &str, success: bool) -> Option<ParsedAuthStatus> {
    if trimmed.is_empty() {
        return None;
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(Value::Object(map)) => Some(interpret_json_object(&map, success)),
        Ok(_) => Some(unavailable_status(success)),
        Err(_) if looks_like_json_text(trimmed) => Some(ParsedAuthStatus {
            state: AcpAuthState::Error,
            identity: None,
            detail: Some("Status unavailable".to_owned()),
        }),
        Err(_) => None,
    }
}

fn interpret_json_object(map: &Map<String, Value>, success: bool) -> ParsedAuthStatus {
    match json_logged_in(map) {
        Some(false) => ParsedAuthStatus {
            state: AcpAuthState::SignedOut,
            identity: None,
            detail: Some("Signed out".to_owned()),
        },
        Some(true) => {
            let identity = extract_json_identity(map);
            let detail = match identity.as_deref() {
                Some(id) => format!("Signed in as {id}"),
                None => match extract_json_auth_method(map) {
                    Some(method) => format!("Signed in ({method})"),
                    None => "Signed in".to_owned(),
                },
            };
            ParsedAuthStatus {
                state: AcpAuthState::SignedIn,
                identity,
                detail: Some(detail),
            }
        }
        None => unavailable_status(success),
    }
}

fn unavailable_status(success: bool) -> ParsedAuthStatus {
    ParsedAuthStatus {
        state: if success {
            AcpAuthState::Unknown
        } else {
            AcpAuthState::Error
        },
        identity: None,
        detail: Some("Status unavailable".to_owned()),
    }
}

fn json_logged_in(map: &Map<String, Value>) -> Option<bool> {
    for key in [
        "loggedIn",
        "logged_in",
        "authenticated",
        "isAuthenticated",
        "signedIn",
        "signed_in",
    ] {
        if let Some(flag) = map.get(key).and_then(Value::as_bool) {
            return Some(flag);
        }
    }
    for key in ["status", "state"] {
        if let Some(raw) = non_empty_str(map, key) {
            match raw.to_ascii_lowercase().as_str() {
                "authenticated" | "signed_in" | "logged_in" | "active" => return Some(true),
                "unauthenticated" | "signed_out" | "logged_out" | "none" => return Some(false),
                _ => {}
            }
        }
    }
    None
}

fn non_empty_str<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|val| !val.is_empty())
}

fn extract_json_identity(map: &Map<String, Value>) -> Option<String> {
    for key in ["email", "username", "user", "account", "login", "identity"] {
        if let Some(val) = non_empty_str(map, key) {
            return Some(val.to_owned());
        }
        if let Some(nested) = map.get(key).and_then(Value::as_object) {
            for sub in ["email", "username", "login", "name"] {
                if let Some(val) = non_empty_str(nested, sub) {
                    return Some(val.to_owned());
                }
            }
        }
    }
    None
}

fn extract_json_auth_method(map: &Map<String, Value>) -> Option<String> {
    for key in ["authMethod", "auth_method"] {
        if let Some(val) = non_empty_str(map, key)
            && !val.eq_ignore_ascii_case("none")
        {
            return Some(val.to_owned());
        }
    }
    None
}

fn parse_text_auth_status(stdout: &str, stderr: &str, success: bool) -> ParsedAuthStatus {
    let combined = match (stdout.is_empty(), stderr.is_empty()) {
        (false, false) => format!("{stdout}\n{stderr}"),
        (false, true) => stdout.to_owned(),
        (true, false) => stderr.to_owned(),
        (true, true) => String::new(),
    };
    if looks_logged_out_text(&combined) {
        return ParsedAuthStatus {
            state: AcpAuthState::SignedOut,
            identity: None,
            detail: Some("Signed out".to_owned()),
        };
    }
    if looks_like_json_text(&combined) {
        return ParsedAuthStatus {
            state: AcpAuthState::Error,
            identity: None,
            detail: Some("Status unavailable".to_owned()),
        };
    }
    if !success || combined.is_empty() {
        return unavailable_status(success);
    }
    let identity = extract_identity(&combined);
    let detail = first_clean_line(&combined).or_else(|| Some("Signed in".to_owned()));
    ParsedAuthStatus {
        state: AcpAuthState::SignedIn,
        identity,
        detail,
    }
}

fn looks_logged_out_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("not logged in")
        || lower.contains("logged out")
        || lower.contains("unauthenticated")
        || lower.contains("no authenticated")
        || lower.contains("not signed in")
        || lower.contains("signed out")
}

fn looks_like_json_text(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.starts_with('{')
        || trimmed.starts_with('[')
        || trimmed.lines().any(looks_like_json_fragment_line)
}

fn looks_like_json_fragment_line(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('{')
        || t.starts_with('}')
        || t.starts_with('[')
        || t.starts_with(']')
        || (t.starts_with('"') && t.contains("\":"))
}

fn first_clean_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !looks_like_json_fragment_line(line))
        .map(|line| line.chars().take(120).collect())
}
