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
