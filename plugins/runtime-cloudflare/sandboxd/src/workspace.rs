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
    run(s, move |e| e.attach(q.epoch, q.seed_manifest).map(Json)).await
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
async fn read(
    State(s): State<AppState>,
    Json(q): Json<WorkspaceFsRead>,
) -> Reply<WorkspaceFsReadRes> {
    run(s, move |e| {
        let bytes = e.fs.fs_read(&q.path)?;
        Ok(Json(WorkspaceFsReadRes {
            content: String::from_utf8(bytes.clone()).ok(),
            bytes,
        }))
    })
    .await
}
fn mutation(ok: bool) -> Json<WorkspaceFsMutationRes> {
    Json(WorkspaceFsMutationRes {
        ok,
        error_code: (!ok).then(|| "old_text_not_found".to_owned()),
    })
}
async fn write(
    State(s): State<AppState>,
    Json(q): Json<WorkspaceFsWrite>,
) -> Reply<WorkspaceFsMutationRes> {
    run(s, move |e| {
        let data = match q.data {
            WorkspaceData::Content(text) => text.into_bytes(),
            WorkspaceData::Bytes(bytes) => bytes,
        };
        e.fs.fs_write(&q.path, &data, q.mode)?;
        Ok(mutation(true))
    })
    .await
}
async fn edit(
    State(s): State<AppState>,
    Json(q): Json<WorkspaceFsEdit>,
) -> Reply<WorkspaceFsMutationRes> {
    run(s, move |e| {
        e.fs.fs_edit(&q.path, &q.old_text, &q.new_text)
            .map(mutation)
    })
    .await
}
async fn delete(
    State(s): State<AppState>,
    Json(q): Json<WorkspaceFsDelete>,
) -> Reply<WorkspaceFsMutationRes> {
    run(s, move |e| {
        e.fs.fs_delete(&q.path)?;
        Ok(mutation(true))
    })
    .await
}
async fn stat(
    State(s): State<AppState>,
    Json(q): Json<WorkspaceFsStat>,
) -> Reply<WorkspaceFsStatRes> {
    run(s, move |e| e.fs.fs_stat(&q.path).map(Json)).await
}
async fn list(
    State(s): State<AppState>,
    Json(q): Json<WorkspaceFsList>,
) -> Reply<WorkspaceFsListRes> {
    run(s, move |e| {
        Ok(Json(WorkspaceFsListRes {
            paths: e.fs.fs_list(&q.path)?,
        }))
    })
    .await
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
            .route("/info", get(info).post(info))
            .route("/attach", post(attach))
            .route("/commit", post(commit))
            .route("/changes", get(query_changes).post(changes))
            .route("/fs/read", post(read))
            .route("/fs/write", post(write))
            .route("/fs/edit", post(edit))
            .route("/fs/delete", post(delete))
            .route("/fs/stat", post(stat))
            .route("/fs/list", post(list))
            .route(
                "/blob/{hash}",
                get(blob).put(put).layer(DefaultBodyLimit::disable()),
            ),
    )
}
