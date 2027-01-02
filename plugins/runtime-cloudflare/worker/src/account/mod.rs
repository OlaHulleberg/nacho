mod db;
mod decisions;
mod devices;
#[cfg(target_arch = "wasm32")]
pub(crate) mod edge;
mod enrollment;
mod index;
#[cfg(target_arch = "wasm32")]
mod plugins;
#[cfg(target_arch = "wasm32")]
pub(crate) mod relay;
#[cfg(target_arch = "wasm32")]
mod routes;
mod sync;
mod threads;
#[cfg(target_arch = "wasm32")]
mod watch;
#[cfg(target_arch = "wasm32")]
pub(crate) use index::{
    Publication, fetch_provider_config, get_thread, scoped_thread, heartbeat, list_threads, notify_pool_changed,
    publish, root_seq, try_publish,
};
#[cfg(target_arch = "wasm32")]
pub(crate) use routes::dispatch;

include!("shared.rs");

fn equal_bytes(left: &[u8], right: &[u8]) -> bool {
    use subtle::ConstantTimeEq;
    bool::from(left.ct_eq(right))
}
