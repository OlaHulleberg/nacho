#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod api;
#[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
mod guest;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod host;
#[cfg(feature = "native")]
pub mod javascript;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod manifest;
#[cfg(feature = "native")]
mod native;
#[cfg(all(test, feature = "native"))]
mod tests;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod vfs_fallback;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
#[cfg(feature = "native")]
pub use native::CodeModeNativePlugin;
