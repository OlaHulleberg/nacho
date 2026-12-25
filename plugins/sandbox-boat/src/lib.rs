mod api;
mod bootstrap;
mod cli;
mod client;
mod gh_bridge;
mod git_access;
use nacho_boat_client::{host, lease, store};
mod hydrate;

mod manifest;
mod recovery;
mod session;
mod sizing;
mod sync;

#[cfg(not(feature = "native"))]
mod guest;

#[cfg(feature = "native")]
mod native;

#[cfg(feature = "native")]
pub use native::SandboxBoatNativePlugin;

#[cfg(test)]
mod workspace_tests;
