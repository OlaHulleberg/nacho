#[cfg(feature = "desktop")]
pub mod acp_stdio;
mod auth;
mod gate;
pub use gate::BootGate;
pub mod capabilities;
#[cfg(any(feature = "desktop", feature = "mobile"))]
pub mod client;
pub mod diagnostics;
pub mod files;
mod mcp_http;
pub mod relay;
pub use relay::boot_headless_kernel;
pub mod remote_http;
pub mod server;
mod ui_client;
pub mod wasm;
mod web;

#[cfg(feature = "desktop")]
pub use acp_stdio::{ACP_PROTOCOL_VERSION, serve_stdio, serve_stdio_lines};
#[cfg(feature = "desktop")]
pub use capabilities::LocalWorkspacePlugin;
pub use capabilities::{
    KernelControlPlugin, LocalEnvPlugin, LocalHttpPlugin, LocalWasmExecPlugin, SqliteStoragePlugin,
};
pub use diagnostics::{DiagnosticLogLayer, default_log_path, init_tracing, init_tracing_default};
pub use files::default_file_staging_dir;
#[cfg(feature = "desktop")]
pub use server::{
    FileStoreDirs, HostBootOverrides, boot_full_kernel, boot_full_kernel_with_options,
    boot_full_kernel_with_overrides, boot_full_kernel_with_policy,
};
#[cfg(feature = "mobile")]
pub use server::{
    boot_cloud_kernel, boot_cloud_kernel_with_app_update, boot_cloud_kernel_with_options,
};
pub use server::{
    build_router, build_router_with_staging_dir, build_router_with_token,
    default_host_dispatch_policy, dispatch_ui_action, serve, serve_with_token,
};
pub use wasm::{WasmTargetMode, WasmtimeLoader};
