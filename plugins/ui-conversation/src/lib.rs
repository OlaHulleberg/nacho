#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod api;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod art;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod cache;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod chat;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod events;
#[cfg(any(
    all(test, feature = "native"),
    all(target_arch = "wasm32", target_os = "wasi")
))]
mod generation;
#[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
mod guest;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod host;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod manifest;
#[cfg(feature = "native")]
mod native;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod nodes;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod pending;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod plugins_page;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod projects;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod providers;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod render;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod repos_view;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod runtime;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod settings_page;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod state;
#[cfg(all(test, feature = "native"))]
mod tests;

#[cfg(feature = "native")]
pub use native::ConversationNativePlugin;