use super::*;

#[test]
fn complete_error_redacts_proxy_endpoint_and_bearer_secret() {
    let endpoint_url = sample_http_config().static_http.endpoint_url;
    let mut headers = BTreeMap::new();
    headers.insert(
        "authorization".into(),
        "Bearer super-secret-proxy-token".into(),
    );
    let endpoint = AcpHostEndpoint {
        host_id: "custom".into(),
        endpoint_url: endpoint_url.clone(),
        headers,
        ephemeral: true,
    };
    let leaked = HostError::new(
        "http",
        format!("POST {endpoint_url}/v1/complete failed with super-secret-proxy-token"),
    );
    let redacted = crate::grant::redact(&endpoint, leaked);
    assert!(!redacted.message.contains(&endpoint_url));
    assert!(!redacted.message.contains("super-secret-proxy-token"));
}
