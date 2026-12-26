use super::{
    AcpHostEndpoint, Host, HostError, HttpRequest, HttpResponse, append_url_path, call_json,
    services,
};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
pub(super) struct Request {
    session_id: String,
    grace_ms: Option<u64>,
    force: Option<bool>,
}

pub(super) async fn pause_session(host: &impl Host, req: Request) -> Result<Value, HostError> {
    let Some(active) = crate::operation::active_turn(host, &req.session_id).await else {
        return Ok(json!({"paused":false}));
    };
    let turn_id = active.turn_id;
    let (endpoint, ticket) = match active.endpoint() {
        Some(endpoint) => (endpoint, None),
        None => {
            let grant = crate::grant::acquire(host, &req.session_id, None).await?;
            (grant.endpoint, grant.ticket)
        }
    };
    let result = send(host, &endpoint, req, turn_id).await;
    crate::grant::release(host, ticket).await;
    result.map_err(|err| crate::grant::redact(&endpoint, err))
}

async fn send(
    host: &impl Host,
    endpoint: &AcpHostEndpoint,
    req: Request,
    turn_id: u64,
) -> Result<Value, HostError> {
    let sid = &req.session_id;
    let mut http = HttpRequest {
        method: "GET".into(),
        url: append_url_path(&endpoint.endpoint_url, "/health"),
        headers: endpoint.headers.clone(),
        body: None,
        timeout_ms: Some(3000),
    };
    let health: HttpResponse = call_json(host, services::HTTP, "request", &http).await?;
    let api = parse(health)?["proxy_api"].as_u64().unwrap_or_default();
    http.method = "POST".into();
    http.headers
        .insert("content-type".into(), "application/json".into());
    if api >= 21 {
        http.url = append_url_path(&endpoint.endpoint_url, &format!("/v1/sessions/{sid}/pause"));
        let body = json!({
            "turn_id": turn_id,
            "grace_ms": req.grace_ms.unwrap_or(20_000),
            "force": req.force.unwrap_or(false)
        });
        http.body = Some(body.to_string());
        let response: HttpResponse = call_json(host, services::HTTP, "request", &http).await?;
        if api != 21 || !matches!(response.status, 404 | 405) {
            return parse(response);
        }
    }
    http.url = append_url_path(
        &endpoint.endpoint_url,
        &format!("/v1/sessions/{sid}/cancel"),
    );
    http.headers
        .insert("x-nacho-turn-id".into(), turn_id.to_string());
    http.body = Some("{}".into());
    let response = parse(call_json(host, services::HTTP, "request", &http).await?)?;
    Ok(json!({"paused":false,"cancelled":response["cancelled"]==true}))
}

fn parse(response: HttpResponse) -> Result<Value, HostError> {
    if response.status != 200 {
        return Err(HostError::new(
            "acp_pause",
            format!("Proxy returned HTTP {}", response.status),
        ));
    }
    serde_json::from_str(&response.body).map_err(|err| HostError::new("acp_pause", err.to_string()))
}
