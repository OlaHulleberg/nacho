use std::fs::File;
use std::io::Read;
use std::path::Path;

use axum::{Json, extract::State, http::StatusCode};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::state::AppState;

const MAX_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Deserialize)]
pub(crate) struct Request {
    path: String,
}

fn open(root: &Path, path: &str) -> std::io::Result<File> {
    use rustix::fs::{Mode, OFlags, openat};

    let mut file = File::open(root)?;
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    for part in path.split('/') {
        if part.is_empty() || part.starts_with('.') || part.contains('\\') {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        file = openat(&file, part, flags, Mode::empty())?.into();
    }
    Ok(file)
}

fn snapshot(root: &Path, path: &str) -> Result<Json<Value>, StatusCode> {
    let file = open(root, path).map_err(|_| StatusCode::NOT_FOUND)?;
    let info = file.metadata().map_err(|_| StatusCode::NOT_FOUND)?;
    if !info.is_file() || info.len() > MAX_BYTES {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| StatusCode::CONFLICT)?;
    if bytes.len() as u64 != info.len() {
        return Err(StatusCode::CONFLICT);
    }
    Ok(Json(
        json!({"size_bytes": info.len(), "bytes_base64": STANDARD.encode(bytes)}),
    ))
}

pub(crate) async fn read(
    State(state): State<AppState>,
    Json(req): Json<Request>,
) -> Result<Json<Value>, StatusCode> {
    tokio::task::spawn_blocking(move || snapshot(&state.workspace_dir, &req.path))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_snapshots_cannot_follow_links_or_escape() -> std::io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        std::fs::write(root.join("file"), [0xff, 0x00])?;
        std::os::unix::fs::symlink(root, root.join("link"))?;
        let result =
            snapshot(root, "file").map_err(|status| std::io::Error::other(status.to_string()))?;
        assert_eq!(result.0["bytes_base64"], "/wA=");
        for path in ["link/file", "../file", "/file", ".git/config"] {
            assert!(snapshot(root, path).is_err());
        }
        Ok(())
    }
}
