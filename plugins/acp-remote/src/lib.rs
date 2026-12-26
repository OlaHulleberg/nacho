mod api;
mod auth;
mod cloud;
mod grant;
mod host;
mod integrations;
mod manifest;
mod models;
mod operation;
mod route;
mod semver;
mod store;
mod stream;
mod sync;
mod ui;
mod updates;
mod usage;
mod usage_delta;

#[cfg(not(feature = "native"))]
mod guest;

#[cfg(feature = "native")]
mod native;

#[cfg(feature = "native")]
pub use native::AcpRemoteNativePlugin;

#[cfg(test)]
mod tests;
