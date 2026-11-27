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