use std::collections::BTreeMap;

type Headers = BTreeMap<String, String>;

pub(crate) fn header_value<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn media_type(value: &str) -> &str {
    value.split(';').next().unwrap_or_default().trim()
}

pub(crate) fn accept_wants_binary(accept: &str) -> bool {
    accept
        .split(',')
        .any(|item| media_type(item).eq_ignore_ascii_case("application/octet-stream"))
}

pub(crate) fn is_binary_content_type(headers: &Headers) -> bool {
    header_value(headers, "content-type").is_some_and(|value| {
        let value = value.to_ascii_lowercase();
        value.starts_with("application/wasm") || value.starts_with("application/octet-stream")
    })
}

pub(crate) fn is_json_content_type(headers: &Headers) -> bool {
    header_value(headers, "content-type").is_some_and(|value| {
        let media = media_type(value).to_ascii_lowercase();
        media == "application/json" || media.ends_with("+json")
    })
}

pub(crate) fn response_body_is_binary(response: &Headers, request: &Headers, status: u16) -> bool {
    is_binary_content_type(response)
        || ((200..300).contains(&status)
            && header_value(request, "accept").is_some_and(accept_wants_binary))
}

