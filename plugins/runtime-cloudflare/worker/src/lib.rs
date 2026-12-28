#[cfg(any(test, target_arch = "wasm32"))]
mod account;
#[cfg(any(test, target_arch = "wasm32"))]
mod alarm;
#[cfg(any(test, target_arch = "wasm32"))]
mod approval_resume;
#[cfg(any(test, target_arch = "wasm32"))]
mod busy;
#[cfg(any(test,target_arch="wasm32"))]
mod update_sql;
#[cfg(any(test, target_arch = "wasm32"))]
mod container_cf;
#[cfg(any(test, target_arch = "wasm32"))]
mod deadline;
#[cfg(target_arch = "wasm32")]
mod decisions_bridge;
#[cfg(target_arch = "wasm32")]
mod exec_cf;
#[cfg(target_arch = "wasm32")]
mod http_cf;
#[cfg(any(test, target_arch = "wasm32"))]
mod http_body;
#[cfg(any(test, target_arch = "wasm32"))]
#[path = "../../src/attachment_upload.rs"]
mod attachment_upload;
#[cfg(any(test, target_arch = "wasm32"))]
mod input_files;
#[cfg(any(test, target_arch = "wasm32"))]
mod stream_cancel;
#[cfg(any(test, target_arch = "wasm32"))]
mod git_cf;
#[cfg(any(test, target_arch = "wasm32"))]
mod github_authority;
#[cfg(any(test, target_arch = "wasm32"))]
mod github_policy;
#[cfg(target_arch = "wasm32")]
mod kernel_control_cf;
#[cfg(target_arch = "wasm32")]
mod mcp_cf;
#[cfg(any(test, target_arch = "wasm32"))]
mod mcp_reply;
#[cfg(any(test, target_arch = "wasm32"))]
mod mcp_route;
#[cfg(any(test, target_arch = "wasm32"))]
mod peer_threads;
#[cfg(any(test, target_arch = "wasm32"))]
mod transfer_objects;
#[cfg(any(test, target_arch = "wasm32"))]
mod pool;
#[cfg(target_arch = "wasm32")]
mod output_ticket;
#[cfg(target_arch = "wasm32")]
mod sandbox_cf;
#[cfg(any(test, target_arch = "wasm32"))]
mod sandbox_errors;
#[cfg(target_arch = "wasm32")]
mod storage_do;
#[cfg(any(test, target_arch = "wasm32"))]
mod storage_overlay;
#[cfg(any(test, target_arch = "wasm32"))]
mod stream_cf;
#[cfg(any(test, target_arch = "wasm32"))]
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
#[cfg(any(test, target_arch = "wasm32"))]
mod workspace_ops;

#[cfg(any(test, target_arch = "wasm32"))]
mod workspace_broker;
