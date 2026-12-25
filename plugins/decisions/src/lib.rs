#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod api;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod ask;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod external;
#[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
mod guest;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod host;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod manifest;
#[cfg(feature = "native")]
mod native;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod projection;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod questions;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod resolve;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod store;
#[cfg(all(test, feature = "native"))]
mod tests;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod ui;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod validate;

#[cfg(feature = "native")]
pub use native::DecisionsNativePlugin;
