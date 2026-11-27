pub fn is_sse(body: &str) -> bool {
    body.lines()
        .any(|line| line.trim_start().starts_with("data:"))
}

pub fn iter_sse_data(body: &str) -> Vec<&str> {
    body.lines()
        .filter_map(|line| line.trim_start().strip_prefix("data:"))
        .map(str::trim)
        .filter(|data| !data.is_empty() && *data != "[DONE]")
        .collect()
}

pub fn extract_error_message(status: u16, body: &str) -> String {
    if let Ok(json) = serde_json::from_str::<serde_json::Value>(body)
        && let Some(msg) = json
            .pointer("/error/message")
            .or_else(|| json.get("message"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
    {
        return format!("{msg} (HTTP {status})");
    }
    let clean = body.trim();
    if clean.is_empty() {
        format!("Provider returned HTTP {status}")
    } else {
        let preview: String = clean.chars().take(180).collect();
        format!("Provider returned HTTP {status}: {preview}")
    }
}

#[cfg(test)]
mod tests {
    use super::{is_sse, iter_sse_data};

    #[test]
    fn detects_sse_payloads() {
        assert!(is_sse("data: {\"ok\":true}\n\n"));
        assert!(!is_sse(r#"{"choices":[]}"#));
    }

    #[test]
    fn extracts_data_lines_and_skips_done() {
        let body = "event: message\n\ndata:  {\"a\":1}\n\ndata:[DONE]\n\ndata:\n";
        assert_eq!(iter_sse_data(body), vec!["{\"a\":1}"]);
    }
}