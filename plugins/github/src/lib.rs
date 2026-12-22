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
#[cfg(all(test, feature = "native"))]
mod approval_tests;
#[cfg(all(test, feature = "native"))]
mod cloud_tests;
#[cfg(all(test, feature = "native"))]
mod commit_tests;
#[cfg(all(test, feature = "native"))]
mod helper_tests;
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
#[cfg(all(test, feature = "native"))]
mod tests;
#[cfg(all(test, feature = "native"))]
mod tests_url_safety;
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

#[cfg(all(test, feature = "native"))]
mod settings_tests;
#[cfg(all(test, feature = "native"))]
mod test_runtime;
