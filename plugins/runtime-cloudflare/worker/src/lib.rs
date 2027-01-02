#[cfg(target_arch = "wasm32")]
mod account;
#[cfg(target_arch = "wasm32")]
mod alarm;
#[cfg(target_arch = "wasm32")]
mod approval_resume;
#[cfg(target_arch = "wasm32")]
mod busy;
#[cfg(target_arch="wasm32")]
mod update_sql;
#[cfg(any(target_arch = "wasm32", test))]
mod container_cf;
#[cfg(target_arch = "wasm32")]
mod deadline;
#[cfg(target_arch = "wasm32")]
mod decisions_bridge;
#[cfg(target_arch = "wasm32")]
mod exec_cf;
#[cfg(target_arch = "wasm32")]
mod http_cf;
#[cfg(target_arch = "wasm32")]
mod http_body;
#[cfg(target_arch = "wasm32")]
#[path = "../../src/attachment_upload.rs"]
mod attachment_upload;
#[cfg(target_arch = "wasm32")]
mod input_files;
#[cfg(target_arch = "wasm32")]
mod stream_cancel;
#[cfg(target_arch = "wasm32")]
mod git_cf;
#[cfg(target_arch = "wasm32")]
mod github_authority;
#[cfg(target_arch = "wasm32")]
mod kernel_control_cf;
#[cfg(target_arch = "wasm32")]
mod mcp_cf;
#[cfg(target_arch = "wasm32")]
mod mcp_reply;
#[cfg(target_arch = "wasm32")]
mod mcp_route;
#[cfg(target_arch = "wasm32")]
mod peer_threads;
#[cfg(target_arch = "wasm32")]
mod plugin_cf;
#[cfg(target_arch = "wasm32")]
mod plugin_proxy;
#[cfg(target_arch = "wasm32")]
mod plugin_store;
#[cfg(target_arch = "wasm32")]
mod transfer_objects;
#[cfg(target_arch = "wasm32")]
mod pool;
#[cfg(target_arch = "wasm32")]
mod output_ticket;
#[cfg(target_arch = "wasm32")]
mod sandbox_cf;
#[cfg(any(target_arch = "wasm32", test))]
mod sandbox_errors;
#[cfg(target_arch = "wasm32")]
mod storage_do;
#[cfg(target_arch = "wasm32")]
mod storage_overlay;
#[cfg(target_arch = "wasm32")]
mod stream_cf;
#[cfg(target_arch = "wasm32")]
mod worker_app;
#[cfg(target_arch = "wasm32")]
mod workspace_cache_cf;

#[cfg(target_arch = "wasm32")]
pub use worker_app::*;
#[cfg(target_arch = "wasm32")]
#[path = "../../src/workspace.rs"]
mod workspace;
#[cfg(target_arch = "wasm32")]
mod workspace_commit;
#[cfg(target_arch = "wasm32")]
mod workspace_ops;

#[cfg(target_arch = "wasm32")]
mod workspace_broker;
