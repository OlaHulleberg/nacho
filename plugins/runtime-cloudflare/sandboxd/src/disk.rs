use crate::state::AppState;

pub fn ensure_headroom(state: &AppState) {
    for (root, relative) in [
        (&state.workspace_dir, "target"),
        (&state.cargo_home, "registry/cache"),
    ] {
        let Ok(stats) = rustix::fs::statvfs(root) else {
            continue;
        };
        if stats.f_bavail.saturating_mul(stats.f_frsize) >= 1 << 30 {
            continue;
        }
        let dir = root.join(relative);
        if dir
            .canonicalize()
            .is_ok_and(|p| p == dir && !p.starts_with("/persist"))
            && (relative != "target" || dir.join("CACHEDIR.TAG").is_file())
            && !dir.join(".git").exists()
        {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
