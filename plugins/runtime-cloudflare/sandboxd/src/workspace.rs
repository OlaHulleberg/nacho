use crate::state::AppState;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::StatusCode,
    routing::{get, post},
};
use nacho_workspace::{WorkspaceEngine, rpc::*};
use std::io;

type Error = (StatusCode, String);
type Reply<T> = Result<Json<T>, Error>;
async fn run<T: Send + 'static>(
    state: AppState,
    f: impl FnOnce(&mut WorkspaceEngine) -> io::Result<T> + Send + 'static,
) -> Result<T, Error> {
    tokio::task::spawn_blocking(move || {
        let mut slot = state
            .engine
            .lock()
            .map_err(|_| io::Error::other("workspace unavailable"))?;
        if slot.is_none() {
            *slot = Some(WorkspaceEngine::open(
                &state.workspace_dir,
                &state.ws_meta_dir,
                state.boot_id,
            )?);
        }
        f(slot
            .as_mut()
            .ok_or_else(|| io::Error::other("workspace unavailable"))?)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| {
        let code = match e.kind() {
            io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
            io::ErrorKind::InvalidData
            | io::ErrorKind::InvalidInput
            | io::ErrorKind::NotADirectory => StatusCode::BAD_REQUEST,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (code, e.to_string())
    })
}

pub async fn info_for_health(state: AppState) -> Option<WorkspaceInfo> {
    run(state, |e| Ok(e.info())).await.ok()
}
async fn info(State(s): State<AppState>) -> Reply<WorkspaceInfo> {
    run(s, |e| Ok(Json(e.info()))).await
}
async fn attach(
    State(s): State<AppState>,
    Json(q): Json<WorkspaceAttachReq>,
) -> Reply<WorkspaceAttachRes> {
    run(s, move |e| {
        e.attach_with_mode(q.epoch, q.seed_manifest, q.overlay)
            .map(Json)
    })
    .await
}
#[derive(serde::Deserialize)]
struct CommitRequest {
    epoch: Option<u64>,
    #[serde(flatten)]
    request: WorkspaceCommitReq,
}

async fn commit(
    State(s): State<AppState>,
    Json(q): Json<CommitRequest>,
) -> Reply<WorkspaceCommitRes> {
    run(s, move |e| {
        if q.epoch.is_some_and(|epoch| epoch != e.manifest().epoch) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "stale_epoch"));
        }
        let q = q.request;
        e.commit(&q.reason, &q.actor, q.explicit_paths).map(Json)
    })
    .await
}
async fn changes(
    State(s): State<AppState>,
    Json(q): Json<WorkspaceChangesReq>,
) -> Reply<WorkspaceChangesRes> {
    run(s, move |e| Ok(Json(e.changes_since(q.seq)))).await
}
async fn query_changes(
    s: State<AppState>,
    Query(q): Query<WorkspaceChangesReq>,
) -> Reply<WorkspaceChangesRes> {
    changes(s, Json(q)).await
}
async fn file(
    State(s): State<AppState>,
    Path(method): Path<String>,
    Json(q): Json<serde_json::Value>,
) -> Reply<serde_json::Value> {
    run(s, move |e| e.fs_rpc(&format!("fs/{method}"), q).map(Json)).await
}
async fn blob(State(s): State<AppState>, Path(key): Path<String>) -> Result<Vec<u8>, Error> {
    run(s, move |e| e.cas.get(&key)).await
}
async fn put(State(s): State<AppState>, Path(key): Path<String>, data: Bytes) -> Result<(), Error> {
    run(s, move |e| e.cas.put(&key, &data)).await
}

pub fn routes() -> Router<AppState> {
    Router::new().nest(
        "/ws/v2",
        Router::new()
            .route("/checkpoint", post(checkpoint))
            .route("/restore", post(restore))
            .route("/info", get(info).post(info))
            .route("/attach", post(attach))
            .route("/hydrate-repo", post(crate::repo::hydrate_repo))
            .route("/commit", post(commit))
            .route("/changes", get(query_changes).post(changes))
            .route("/fs/{method}", post(file))
            .route(
                "/blob/{hash}",
                get(blob).put(put).layer(DefaultBodyLimit::disable()),
            ),
    )
}

#[derive(serde::Deserialize)]
struct Cursor {
    epoch: u64,
    seq: u64,
}
async fn checkpoint(
    State(s): State<AppState>,
    Json(cursor): Json<Cursor>,
) -> Reply<serde_json::Value> {
    run(s, move |e| {
        let info = e.info();
        let reset = cursor.epoch != info.epoch;
        let base = reset.then(|| e.journal_base());
        let changes = e.changes_since(if reset { 0 } else { cursor.seq });
        Ok(Json(
            serde_json::json!({"info":info,"base":base,"commits":changes.commits}),
        ))
    })
    .await
}
#[derive(serde::Deserialize)]
struct Restore {
    base: Manifest,
    commits: Vec<WorkspaceCommit>,
}
async fn restore(State(s): State<AppState>, Json(q): Json<Restore>) -> Reply<WorkspaceInfo> {
    run(s, move |e| e.restore_journal(q.base, q.commits).map(Json)).await
}
