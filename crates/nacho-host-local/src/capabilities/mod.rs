pub mod cloud_auth_local;
pub mod exec_local_wasm;
pub mod http_local;
pub mod kernel_control;
pub mod storage_sqlite;

pub use cloud_auth_local::LocalCloudAuthPlugin;
pub use exec_local_wasm::LocalWasmExecPlugin;
pub use http_local::LocalHttpPlugin;
pub use kernel_control::KernelControlPlugin;
pub use storage_sqlite::SqliteStoragePlugin;
