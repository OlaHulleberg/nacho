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

#[cfg(test)]
mod tests {
    use super::*;

    fn content_type(value: &str) -> Headers {
        Headers::from([("Content-Type".into(), value.into())])
    }

    #[test]
    fn binary_accept_only_overrides_successful_responses() {
        let request = Headers::from([(
            "Accept".into(),
            "text/plain, Application/Octet-Stream ; q=1".into(),
        )]);
        let json = content_type("application/json; charset=utf-8");
        assert!(is_json_content_type(&json));
        assert!(response_body_is_binary(&json, &request, 200));
        assert!(!response_body_is_binary(&json, &request, 404));
        assert!(!response_body_is_binary(&json, &Headers::new(), 200));
    }

    #[test]
    fn content_types_distinguish_json_diff_and_binary() {
        assert!(is_json_content_type(&content_type(
            "Application/Vnd.Github+JSON; charset=utf-8"
        )));
        assert!(!is_json_content_type(&content_type(
            "application/vnd.github.v3.diff"
        )));
        for value in [
            "application/wasm",
            "Application/Octet-Stream; charset=binary",
        ] {
            assert!(response_body_is_binary(
                &content_type(value),
                &Headers::new(),
                404
            ));
        }
    }
}
