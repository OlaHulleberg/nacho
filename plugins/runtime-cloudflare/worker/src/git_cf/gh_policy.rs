use serde_json::Value;

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }
            let high = hex_value(bytes[index + 1])?;
            let low = hex_value(bytes[index + 2])?;
            out.push((high << 4) | low);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn repo_segment_valid(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value.len() <= 100
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
}

pub(crate) fn gh_path_valid(path: &str) -> bool {
    let raw = path.split('?').next().unwrap_or_default();
    if raw.split('/').skip(1).enumerate().any(|(i, s)| {
        matches!(s, "." | "..")
            || (i < 3 && s.contains('%'))
            || ["%25", "%2e", "%2f", "%5c"]
                .iter()
                .any(|v| s.to_ascii_lowercase().contains(v))
    }) {
        return false;
    }
    path.starts_with('/')
        && path.len() <= 2048
        && !path.starts_with("//")
        && !path.contains(['\\', '#', '\0'])
        && !path.chars().any(|ch| ch.is_control() || ch.is_whitespace())
        && !path.contains("://")
}

pub(crate) fn gh_graphql_is_mutation(body: Option<&Value>) -> bool {
    let Some(query) = body
        .and_then(|value| value.get("query"))
        .and_then(Value::as_str)
    else {
        return true;
    };
    let trimmed = query.trim_start();
    let without_comments = trimmed
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    let text = without_comments.trim_start();
    if !text.starts_with('{') && !text.starts_with("query ") && !text.starts_with("query{") {
        return true;
    }
    without_comments
        .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
        .any(|token| token == "mutation")
}

pub(super) fn is_repo_path(path: &str) -> bool {
    let path_only = path.split('?').next().unwrap_or(path);
    path_only
        .split('/')
        .nth(1)
        .is_some_and(|segment| segment.eq_ignore_ascii_case("repos"))
}

pub(crate) fn gh_repo_from_path(path: &str) -> Option<(String, String)> {
    let path_only = path.split('?').next().unwrap_or(path);
    let parts: Vec<&str> = path_only
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    if parts.len() < 3 || !parts[0].eq_ignore_ascii_case("repos") {
        return None;
    }
    let owner = percent_decode(parts[1])?;
    let repo = percent_decode(parts[2])?;
    (repo_segment_valid(&owner) && repo_segment_valid(&repo)).then_some((owner, repo))
}
