pub(crate) mod access;
#[cfg(target_arch = "wasm32")]
mod bridge;
mod history;
mod index;
mod status;
pub(crate) use index::account_meta;
#[cfg(target_arch = "wasm32")]
mod sync;

#[cfg(target_arch = "wasm32")]
pub(crate) use bridge::DeviceUi;
#[cfg(target_arch = "wasm32")]
pub(crate) use status::register_status;
#[cfg(target_arch = "wasm32")]
pub(crate) type DeviceResult<T> = Result<T, (&'static str, nacho_kernel::KernelError)>;
#[cfg(target_arch = "wasm32")]
use worker::{Env, Request, Response};

pub(crate) const WINDOW: &str = "ui_conv_window";
#[cfg(target_arch = "wasm32")]
pub(crate) const PREFIX: &str = "device-ui/";
#[cfg(target_arch = "wasm32")]
pub(crate) const LIVE_PATH: &str = "/internal/device-ui/live";
#[cfg(target_arch = "wasm32")]
pub(crate) const MUTATE_PATH: &str = "/internal/device-ui/session";

#[cfg(target_arch = "wasm32")]
pub(crate) fn is_path(path: &str) -> bool {
    matches!(
        path,
        "/ui/device" | "/ui/device/update" | "/ui/device/action"
    )
}

#[cfg(target_arch = "wasm32")]
pub(crate) async fn route(env: &Env, req: Request) -> worker::Result<Response> {
    let Some(device) = req.headers().get(crate::account::edge::DEVICE)? else {
        return Response::error("unauthorized", 401);
    };
    let ns = env.durable_object(crate::worker_app::SESSION_BINDING)?;
    let stub = ns.id_from_name(&format!("{PREFIX}{device}"))?.get_stub()?;
    stub.fetch_with_request(req).await
}

#[cfg(test)]
mod tests;
