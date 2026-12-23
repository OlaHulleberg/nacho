pub mod acp_stdio;
mod auth;
pub mod capabilities;
pub mod client;
pub mod diagnostics;
pub mod files;
mod mcp_http;
pub mod remote_http;
pub mod server;
mod ui_client;
pub mod wasm;
mod web;

pub use acp_stdio::{ACP_PROTOCOL_VERSION, serve_stdio, serve_stdio_lines};
pub use capabilities::{
    KernelControlPlugin, LocalEnvPlugin, LocalHttpPlugin, LocalWasmExecPlugin,
    LocalWorkspacePlugin, SqliteStoragePlugin,
};
pub use diagnostics::{DiagnosticLogLayer, default_log_path, init_tracing, init_tracing_default};
pub use files::default_file_staging_dir;
pub use server::{
    FileStoreDirs, HostBootOverrides, boot_full_kernel, boot_full_kernel_with_options,
    boot_full_kernel_with_overrides, boot_full_kernel_with_policy, build_router,
    build_router_with_staging_dir, build_router_with_token, default_host_dispatch_policy,
    dispatch_ui_action, serve, serve_with_token,
};
pub use wasm::WasmtimeLoader;
