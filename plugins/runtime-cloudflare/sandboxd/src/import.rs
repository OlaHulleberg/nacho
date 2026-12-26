use std::path::Path;

use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use futures_util::StreamExt;
use rustix::fd::OwnedFd;
use rustix::fs::{AtFlags, Mode, OFlags, linkat, mkdirat, open, openat, unlinkat};
use rustix::io::Errno;
use serde::Deserialize;
use tokio::io::AsyncWriteExt;

use crate::state::AppState;

#[derive(Deserialize)]
pub(crate) struct Destination {
    path: String,
}

struct Staged {
    parent: OwnedFd,
    name: String,
    file: tokio::fs::File,
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = unlinkat(&self.parent, self.name.as_str(), AtFlags::empty());
    }
}

fn stage(root: &Path, path: &str) -> Result<Staged, StatusCode> {
    if path.len() > 1024
        || path.contains(['\\', ':'])
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|part| part.is_empty() || part.starts_with('.'))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut parent = open(root, flags, Mode::empty()).map_err(|_| StatusCode::CONFLICT)?;
    let mut parts = path.split('/');
    parts.next_back();
    for part in parts {
        match mkdirat(&parent, part, Mode::RWXU) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(_) => return Err(StatusCode::CONFLICT),
        }
        parent = openat(&parent, part, flags, Mode::empty()).map_err(|_| StatusCode::CONFLICT)?;
    }
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let name = format!(".import-{:032x}", u128::from_be_bytes(random));
    let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = openat(&parent, name.as_str(), flags, Mode::RUSR | Mode::WUSR)
        .map_err(|_| StatusCode::CONFLICT)?;
    Ok(Staged {
        parent,
        name,
        file: tokio::fs::File::from_std(file.into()),
    })
}

pub(crate) async fn receive(
    State(state): State<AppState>,
    Query(dest): Query<Destination>,
    headers: HeaderMap,
    body: Body,
) -> Result<(), StatusCode> {
    let mut remaining = headers
        .get("x-file-size")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or(StatusCode::BAD_REQUEST)?;
    if remaining > 512 * 1024 * 1024 {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let mut staged = stage(&state.workspace_dir, &dest.path)?;
    let mut input = body.into_data_stream();
    while let Some(chunk) = input.next().await {
        let bytes = chunk.map_err(|_| StatusCode::BAD_REQUEST)?;
        remaining = remaining
            .checked_sub(bytes.len() as u64)
            .ok_or(StatusCode::PAYLOAD_TOO_LARGE)?;
        staged
            .file
            .write_all(&bytes)
            .await
            .map_err(|_| StatusCode::INSUFFICIENT_STORAGE)?;
    }
    if remaining != 0 {
        return Err(StatusCode::BAD_REQUEST);
    }
    staged
        .file
        .flush()
        .await
        .map_err(|_| StatusCode::INSUFFICIENT_STORAGE)?;
    let name = dest
        .path
        .rsplit('/')
        .next()
        .ok_or(StatusCode::BAD_REQUEST)?;
    linkat(
        &staged.parent,
        staged.name.as_str(),
        &staged.parent,
        name,
        AtFlags::empty(),
    )
    .map_err(|_| StatusCode::CONFLICT)
}
