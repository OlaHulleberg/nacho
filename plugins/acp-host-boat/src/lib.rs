mod api;
use nacho_boat_client::{host, lease, store};

mod manifest;
mod provision;
mod release;
mod route;

#[cfg(not(feature = "native"))]
mod guest;

#[cfg(all(feature = "native", all(target_arch = "wasm32", target_os = "unknown")))]
mod lease_lock;
#[cfg(all(feature = "native", all(target_arch = "wasm32", target_os = "unknown")))]
pub use lease_lock::LeaseLock;

#[cfg(feature = "native")]
mod native;

#[cfg(feature = "native")]
pub use native::AcpHostBoatNativePlugin;

