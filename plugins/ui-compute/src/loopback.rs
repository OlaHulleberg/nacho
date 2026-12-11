use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoopbackTarget {
    pub port: u16,
    pub path: String,
}

pub(crate) fn extract_loopback_redirect(auth_url: &str) -> Option<LoopbackTarget> {
    let (_, query) = auth_url.split_once('?')?;
    let query = query.split('#').next().unwrap_or(query);
    for pair in query.split('&') {
        let Some((key, val)) = pair.split_once('=') else {
            continue;
        };
        if key != "redirect_uri" {
            continue;
        }
        let decoded = percent_decode(val);
        if let Some(target) = parse_loopback_uri(&decoded) {
            return Some(target);
        }
    }
    None
}

pub(crate) fn build_callback_url(target: &LoopbackTarget, params: &BTreeMap<String, String>) -> String {
    let scheme = "http";
    let mut url = format!("{scheme}://127.0.0.1:{}{}", target.port, target.path);
    if !params.is_empty() {
        url.push('?');
        for (idx, (k, v)) in params.iter().enumerate() {
            if idx > 0 {
                url.push('&');
            }
            url.push_str(&percent_encode(k));
            url.push('=');
            url.push_str(&percent_encode(v));
        }
    }
    url
}

fn parse_loopback_uri(uri: &str) -> Option<LoopbackTarget> {
    let (scheme, after) = uri.split_once("://")?;
    if scheme != "http" {
        return None;
    }
    let rest = after
        .strip_prefix("127.0.0.1:")
        .or_else(|| after.strip_prefix("localhost:"))?;
    let (port_str, raw_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let port: u16 = port_str.parse().ok()?;
    if port == 0 {
        return None;
    }
    let path = raw_path
        .split(['?', '#'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("/")
        .to_owned();
    Some(LoopbackTarget { port, path })
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
