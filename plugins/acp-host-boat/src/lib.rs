mod api;
use nacho_boat_client::{host, lease};

mod manifest;
mod provision;
mod store;

#[cfg(not(feature = "native"))]
mod guest;

#[cfg(feature = "native")]
mod native;

#[cfg(feature = "native")]
pub use native::AcpHostBoatNativePlugin;

#[cfg(test)]
mod tests;
