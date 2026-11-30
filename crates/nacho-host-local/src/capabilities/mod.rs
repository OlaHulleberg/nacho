pub mod browser_auth;
pub mod env_local;
pub mod exec_local_wasm;
pub mod http_local;
pub mod kernel_control;
pub mod storage_sqlite;
pub mod timer_local;
pub mod workspace_local;

pub use browser_auth::LocalBrowserAuthPlugin;
pub use env_local::LocalEnvPlugin;
pub use exec_local_wasm::LocalWasmExecPlugin;
pub use http_local::LocalHttpPlugin;
pub use kernel_control::KernelControlPlugin;
pub use storage_sqlite::SqliteStoragePlugin;
pub use timer_local::LocalTimerPlugin;
pub use workspace_local::LocalWorkspacePlugin;
