pub mod capabilities;
pub mod wasm;

pub use capabilities::{LocalHttpPlugin, LocalWasmExecPlugin, SqliteStoragePlugin};
pub use wasm::WasmtimeLoader;