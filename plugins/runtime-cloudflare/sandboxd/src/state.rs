use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone)]
pub struct AppState {
    pub engine: Arc<std::sync::Mutex<Option<nacho_workspace::WorkspaceEngine>>>,
    pub ws_meta_dir: PathBuf,
    pub workspace_dir: PathBuf,
    pub cargo_home: PathBuf,
    pub persist_dir: PathBuf,
    pub tmp_dir: PathBuf,
    pub started_at: Instant,
    pub boot_id: String,
}

fn new_boot_id() -> String {
    let mut bytes = [0_u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|dur| dur.as_nanos())
            .unwrap_or_default();
        bytes[..].copy_from_slice(&seed.to_le_bytes());
    }
    let mut out = String::with_capacity(32);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

impl AppState {
    pub fn new(
        workspace_dir: PathBuf,
        cargo_home: PathBuf,
        persist_dir: PathBuf,
        tmp_dir: PathBuf,
    ) -> Self {
        Self {
            ws_meta_dir: persist_dir.join("ws").join("default"),
            engine: Arc::default(),
            workspace_dir,
            cargo_home,
            persist_dir,
            tmp_dir,
            started_at: Instant::now(),
            boot_id: new_boot_id(),
        }
    }
}

pub fn safe_rel_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim().trim_start_matches("./");
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return None;
    }
    let mut out = PathBuf::new();
    for seg in trimmed.split(['/', '\\']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return None;
        }
        out.push(seg);
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}
