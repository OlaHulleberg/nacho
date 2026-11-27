#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod api;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod catalog;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod checksum;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod effects;
#[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
mod guest;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod host;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod manifest;
#[cfg(feature = "native")]
mod native;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod registry;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod store;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod surface;
#[cfg(all(test, feature = "native"))]
mod tests;

#[cfg(feature = "native")]
pub use native::MarketplaceNativePlugin;
