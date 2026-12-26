#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod api;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod capabilities;
#[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
mod guest;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod host;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod mailbox;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod manifest;
#[cfg(feature = "native")]
mod native;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod peer;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod runtime;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod store;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod tasks;
#[cfg(all(test, feature = "native"))]
mod tests;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod threads;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod tools;
#[cfg(any(feature = "native", all(target_arch = "wasm32", target_os = "wasi")))]
mod transfer;
#[cfg(feature = "native")]
pub use transfer::{Direction, FileTransfer, TransferSource};

#[cfg(feature = "native")]
pub use native::{BackgroundExecutor, OrchestrationNativePlugin, PeerThreads};
#[cfg(feature = "native")]
pub use peer::{ListThreadsReq, ListThreadsRes, PeerLaunchReq, PeerSendReq, ThreadEntry};
#[cfg(feature = "native")]
pub use threads::sanitize_thread_events;
