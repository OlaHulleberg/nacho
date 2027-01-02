use nacho_contracts::ui::{UiClientContext, UiClientRequest};
use nacho_kernel::{KernelError, Payload};
use serde::Serialize;

fn parse(raw: &str) -> Option<UiClientContext> {
    if raw.len() > 512 {
        return None;
    }
    validate(serde_json::from_str(raw).ok()?)
}

pub(super) fn validate(client: UiClientContext) -> Option<UiClientContext> {
    let valid = (1..=32).contains(&client.os.len())
        && client
            .os
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    valid.then_some(client)
}

pub(super) fn with_context<T: Serialize>(
    client_context: Option<UiClientContext>,
    request: T,
) -> Result<Payload, KernelError> {
    Payload::json(&UiClientRequest {
        request,
        client_context,
    })
}

#[cfg(target_arch = "wasm32")]
pub(super) fn context(req: &worker::Request) -> Result<Option<UiClientContext>, KernelError> {
    let raw = req
        .headers()
        .get("x-nacho-ui-client")
        .map_err(super::worker_failure)?;
    Ok(raw.as_deref().and_then(parse))
}

#[cfg(target_arch = "wasm32")]
pub(super) fn input<T: Serialize>(
    req: &worker::Request,
    request: T,
) -> Result<Payload, KernelError> {
    with_context(context(req)?, request)
}

