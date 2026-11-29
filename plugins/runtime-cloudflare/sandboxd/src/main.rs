mod changes;
mod exec;
mod hydrate;
mod state;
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
    workspace: String,
    hydrated: bool,
    uptime_secs: u64,
}

async fn health(State(state): State<AppState>) -> Json<HealthRes> {
    Json(HealthRes {
        ok: true,
        workspace: state.workspace_dir.to_string_lossy().into_owned(),
        hydrated: state.is_hydrated().await,
        uptime_secs: state.started_at.elapsed().as_secs(),
    })
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/hydrate", post(hydrate::hydrate))
        .route("/sync", post(hydrate::sync))
        .route("/reset", post(hydrate::reset))
        .route("/exec", post(exec::exec_sync))
        .route("/exec/stream", post(exec::exec_stream))
        .route("/changes", get(changes::get_changes))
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
    std::fs::create_dir_all(&workspace_dir)?;
    std::fs::create_dir_all(&cargo_home)?;
    let app = router(AppState::new(workspace_dir, cargo_home));
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}
