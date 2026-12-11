mod api;
mod auth;
mod host;
mod integrations;
mod manifest;
mod models;
mod store;
mod stream;
mod ui;

#[cfg(not(feature = "native"))]
mod guest;

#[cfg(feature = "native")]
mod native;

#[cfg(feature = "native")]
pub use native::AcpRemoteNativePlugin;

#[cfg(test)]
mod tests;
