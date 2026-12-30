use std::collections::BTreeMap;

#[cfg(target_arch = "wasm32")]
use serde_json::Value;

#[cfg(target_arch = "wasm32")]
use super::db::AuthorityError;

pub(crate) const INTERNAL_HEADER: &str = "x-nacho-internal";
pub(crate) const INTERNAL_VALUE: &str = "1";

#[cfg(target_arch = "wasm32")]
pub(crate) async fn notify_account_settings(env: &worker::Env) {
    let Ok(namespace) = env.durable_object("NACHO_SESSION") else {
        return;
    };
    let Ok(stub) = namespace
        .id_from_name("account-v1")
        .and_then(|id| id.get_stub())
    else {
        return;
    };
    let mut init = worker::RequestInit::new();
    init.with_method(worker::Method::Post);
    init.headers
        .set("content-type", "application/json")
        .ok();
    init.with_body(Some("{}".into()));
    let Ok(request) = worker::Request::new_with_init(
        "https://nacho.internal/internal/notify/github-settings",
        &init,
    ) else {
        return;
    };
    let _ = crate::deadline::within(1_500, stub.fetch_with_request(request)).await;
}

#[cfg(target_arch = "wasm32")]
pub(crate) struct UiResponse {
    pub status: u16,
    pub value: Value,
}

#[cfg(target_arch = "wasm32")]
pub(crate) async fn ui_call(
    env: &worker::Env,
    caller: Option<&nacho_contracts::session::SessionMeta>,
    path: &str,
    body: Value,
) -> Result<UiResponse, AuthorityError> {
    let namespace = env
        .durable_object("NACHO_SESSION")
        .map_err(|_| ui_unavailable())?;
    let stub = namespace
        .id_from_name("ui")
        .and_then(|id| id.get_stub())
        .map_err(|_| ui_unavailable())?;
    let mut init = worker::RequestInit::new();
    init.with_method(worker::Method::Post);
    init.headers
        .set("content-type", "application/json")
        .map_err(|_| ui_unavailable())?;
    init.headers
        .set(INTERNAL_HEADER, INTERNAL_VALUE)
        .map_err(|_| ui_unavailable())?;
    if let Some(caller) = caller {
        init.headers
            .set(crate::worker_app::CALLER_ZONE_HEADER, &caller.zone_id)
            .map_err(|_| ui_unavailable())?;
        init.headers
            .set(crate::worker_app::CALLER_SESSION_HEADER, &caller.id)
            .map_err(|_| ui_unavailable())?;
    }
    let payload = serde_json::to_string(&body).map_err(|_| ui_unavailable())?;
    init.with_body(Some(payload.into()));
    let url = format!("https://nacho.internal{path}");
    let request = worker::Request::new_with_init(&url, &init)
        .map_err(|_| ui_unavailable())?;
    let mut response = crate::deadline::within(15_000, stub.fetch_with_request(request))
        .await
        .ok_or_else(ui_unavailable)?
        .map_err(|_| ui_unavailable())?;
    let status = response.status_code();
    let text = response.text().await.map_err(|_| ui_unavailable())?;
    let value = serde_json::from_str::<Value>(&text).unwrap_or_else(|_| {
        serde_json::json!({"error":"github_authority_unavailable","message":"Cloud GitHub authority returned an invalid response."})
    });
    Ok(UiResponse { status, value })
}

#[cfg(target_arch = "wasm32")]
fn ui_unavailable() -> AuthorityError {
    AuthorityError::new(
        502,
        "github_authority_unavailable",
        "Cloud GitHub authority is unavailable.",
    )
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn error_from_response(status: u16, value: &Value) -> AuthorityError {
    let code = value["error"].as_str().unwrap_or("github_authority_error");
    let message = value["message"]
        .as_str()
        .or_else(|| value["error"].as_str())
        .unwrap_or("Cloud GitHub authority request failed.");
    let kind = if code == "conflict" {
        "conflict"
    } else {
        "github_authority_error"
    };
    AuthorityError::new(status.max(400), kind, message.to_owned())
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn json_value<T: serde::Serialize>(value: &T) -> Result<Value, AuthorityError> {
    serde_json::to_value(value).map_err(|_| {
        AuthorityError::new(
            500,
            "github_authority_encode",
            "Cloud GitHub authority could not encode the response.",
        )
    })
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn decode_value<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, AuthorityError> {
    serde_json::from_value(value).map_err(|_| {
        AuthorityError::new(
            502,
            "github_authority_decode",
            "Cloud GitHub authority returned an invalid response.",
        )
    })
}

#[allow(dead_code)]
pub(crate) fn internal_headers() -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    headers.insert(INTERNAL_HEADER.to_owned(), INTERNAL_VALUE.to_owned());
    headers
}
