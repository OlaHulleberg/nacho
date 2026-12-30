#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod actor;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod api;
#[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
mod guest;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod host;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod manifest;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod members;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod mentions;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod messages;
#[cfg(feature = "native")]
mod native;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod scopes;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod store;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod tools;
#[cfg(any(target_arch = "wasm32", feature = "native"))]
mod wake;
#[cfg(feature = "native")]
pub use native::ChannelRouter;

#[cfg(feature = "native")]
pub use native::ChannelsNativePlugin;
