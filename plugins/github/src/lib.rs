#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod api;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod client;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod cloud;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod commit;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod coauthor;
#[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
mod guest;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod host;
pub mod policy_rules;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod manifest;
#[cfg(feature = "native")]
mod native;
#[cfg(feature = "native")]
pub mod webhook;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod ops;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod store;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod tools;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod ui;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod write;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod url;

#[cfg(feature = "native")]
pub use native::GithubNativePlugin;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
pub use write::proof::{ProofError, VerifiedAncestry, verify_ancestry};

