#[cfg(feature = "native")]
mod api;
#[cfg(feature = "native")]
mod host;
#[cfg(feature = "native")]
mod listener;
#[cfg(feature = "native")]
pub mod webhook;
#[cfg(feature = "native")]
mod manifest;
#[cfg(feature = "native")]
mod model;
#[cfg(feature = "native")]
mod native;
#[cfg(feature = "native")]
mod program;
#[cfg(feature = "native")]
mod timer;
#[cfg(feature = "native")]
mod schedule;
#[cfg(feature = "native")]
mod store;
#[cfg(all(test, feature = "native"))]
mod tests;
#[cfg(feature = "native")]
mod tools;

#[cfg(feature = "native")]
pub use native::AutomationsNativePlugin;
