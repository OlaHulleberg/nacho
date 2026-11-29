#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod api;
#[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
mod guest;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod host;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod kernel;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod manifest;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod models_dev;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod models_fetch;
#[cfg(feature = "native")]
mod native;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod presets;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod reasoning;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod state;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod store;
#[cfg(all(test, feature = "native"))]
mod tests;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod vision;

#[cfg(feature = "native")]
pub use native::ProvidersNativePlugin;