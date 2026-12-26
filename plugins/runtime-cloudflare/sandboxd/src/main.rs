mod binary;
mod changes;
mod exec;
mod gh_bridge;
mod git_env;
mod hydrate;
mod import;
mod state;
mod storage;
#[cfg(test)]
mod tests;

use std::net::SocketAddr;
use std::path::PathBuf;

use axum::extract::{DefaultBodyLimit, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Serialize;

use crate::state::AppState;

const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

#[derive(Serialize)]
struct HealthRes {
    ok: bool,
    boot_id: String,
    workspace: String,
    persist_dir: String,
    hydrated: bool,
    uptime_secs: u64,
}

async fn health(State(state): State<AppState>) -> Json<HealthRes> {
    Json(HealthRes {
        ok: true,
        boot_id: state.boot_id.clone(),
        workspace: state.workspace_dir.to_string_lossy().into_owned(),
        persist_dir: state.persist_dir.to_string_lossy().into_owned(),
        hydrated: state.is_hydrated().await,
        uptime_secs: state.started_at.elapsed().as_secs(),
    })
}

pub fn router(state: AppState) -> Router {
    let storage_import = post(storage::import_scope)
        .layer(DefaultBodyLimit::max(storage::MAX_ARCHIVE_BYTES));
    Router::new()
        .route("/health", get(health))
        .route("/hydrate", post(hydrate::hydrate))
        .route("/sync", post(hydrate::sync))
        .route("/reset", post(hydrate::reset))
        .route("/exec", post(exec::exec_sync))
        .route("/exec/stream", post(exec::exec_stream))
        .route("/changes", get(changes::get_changes))
        .route("/read-bytes", post(binary::read))
        .route("/stream-file", post(binary::stream_file))
        .route("/import-file", post(import::receive))
        .route("/storage/export", get(storage::export_scope))
        .route("/storage/import", storage_import)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let port: u16 = std::env::var("NACHO_SANDBOX_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8080);
    let workspace_dir = PathBuf::from(
        std::env::var("NACHO_WORKSPACE_DIR").unwrap_or_else(|_| "/workspace".to_owned()),
    );
    let cargo_home = PathBuf::from(
        std::env::var("CARGO_HOME").unwrap_or_else(|_| "/cache/cargo".to_owned()),
    );
    let persist_dir = PathBuf::from(
        std::env::var("NACHO_PERSIST_DIR").unwrap_or_else(|_| "/persist".to_owned()),
    );
    let tmp_dir =
        PathBuf::from(std::env::var("NACHO_TMP_DIR").unwrap_or_else(|_| "/tmp".to_owned()));
    std::fs::create_dir_all(&workspace_dir)?;
    std::fs::create_dir_all(&cargo_home)?;
    std::fs::create_dir_all(&persist_dir)?;
    std::fs::create_dir_all(&tmp_dir)?;
    gh_bridge::ensure_ready();
    let app = router(AppState::new(workspace_dir, cargo_home, persist_dir, tmp_dir));
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}
