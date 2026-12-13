use nacho_contracts::session::{SetTitleReq, SetTitleRes, TitleSource};

use super::*;
use crate::host::call_json;

pub(super) async fn save<H: Host>(
    host: &H,
    id: &str,
    field: &str,
    payload: &Value,
) -> Result<(), String> {
    let title = payload["fields"][field]
        .as_str()
        .or_else(|| payload["value"].as_str())
        .unwrap_or_default()
        .trim();
    if title.is_empty() {
        return Err("Enter a title".into());
    }
    let request = SetTitleReq {
        id: id.to_owned(),
        title: title.chars().take(160).collect(),
        source: TitleSource::Manual,
        only_if_not_manual: false,
        expected_title: None,
    };
    let response: SetTitleRes = call_json(host, services::SESSION, "set_title", &request)
        .await
        .map_err(|error| error.message)?;
    if !response.updated {
        return Err("Thread could not be renamed".into());
    }
    Ok(())
}

pub(super) async fn regenerate<H: Host>(host: &H, payload: &Value) -> UiActionRes {
    let Some(id) = state::payload_string(payload, "session_id").filter(|id| !id.is_empty()) else {
        return failed("Missing thread".into());
    };
    let request = json!({"session_id": id});
    match host
        .call(services::THREAD_TITLES, "regenerate", request)
        .await
    {
        Ok(data) => done(data),
        Err(_) => failed("Could not regenerate the thread title".into()),
    }
}
