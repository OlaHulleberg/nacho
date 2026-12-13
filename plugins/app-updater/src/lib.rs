#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod api;
#[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
mod guest;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod host;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod manifest;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod managed;
#[cfg(feature = "native")]
mod native;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod state;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod ui;
#[cfg(all(test, feature = "native"))]
mod tests;

#[cfg(feature = "native")]
pub use native::AppUpdaterNativePlugin;
