mod api;
mod cli;
mod client;
use nacho_boat_client::{host, lease};
mod hydrate;

mod manifest;
mod sizing;
mod store;

#[cfg(not(feature = "native"))]
mod guest;

#[cfg(feature = "native")]
mod native;

#[cfg(feature = "native")]
pub use native::SandboxBoatNativePlugin;

#[cfg(test)]
mod tests;
