mod api;
use nacho_boat_client::{host, lease, store};

mod manifest;
mod provision;
mod release;

#[cfg(not(feature = "native"))]
mod guest;

#[cfg(feature = "native")]
mod native;

#[cfg(feature = "native")]
pub use native::AcpHostBoatNativePlugin;

#[cfg(test)]
mod tests;
