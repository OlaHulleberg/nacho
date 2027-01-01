mod api;
mod auth;
mod catalog;
mod crypto;
mod host;
mod manifest;
mod model;
mod repo_url;
mod store;

#[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
mod guest;

#[cfg(feature = "native")]
mod native;

#[cfg(feature = "native")]
pub use native::{PluginReposNativePlugin, read_official_index};

#[cfg(test)]
mod tests;
