#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod api;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod coordinator;
#[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
mod guest;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod host;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod inventory;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod live;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod managed;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod manifest;
#[cfg(feature = "native")]
mod native;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod schedule;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod state;
#[cfg(all(test, feature = "native"))]
mod tests;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod ui;

#[cfg(feature = "native")]
pub use native::AppUpdaterNativePlugin;
