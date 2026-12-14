#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod agents;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod api;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod cache;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod clock;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod compute;
#[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
mod guest;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod host;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod lineage;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod manifest;
#[cfg(feature = "native")]
mod native;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod nodes;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod projects;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod render;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod state;
#[cfg(all(test, feature = "native"))]
mod tests;

#[cfg(feature = "native")]
pub use native::WorkbenchNativePlugin;
