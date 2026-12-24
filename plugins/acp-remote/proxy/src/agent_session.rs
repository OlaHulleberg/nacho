use std::path::PathBuf;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

pub(crate) const PRIVATE_ENV: [&str; 3] = ["NACHO_ACP_TOKEN", "NACHO_MCP_TOKEN", "NACHO_MCP_URL"];

pub(crate) fn workspace(session: Option<&str>) -> Result<PathBuf, String> {
    let name = match session {
        Some(id) => format!("session-{}", URL_SAFE_NO_PAD.encode(id)),
        None => "discovery".to_owned(),
    };
    let dir = std::env::home_dir()
        .ok_or("Agent sessions need a private home directory")?
        .join(".nacho/acp-workspaces")
        .join(name);
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .recursive(true)
        .create(&dir)
        .map_err(|e| format!("Agent workspace: {e}"))?;
    if dir.is_symlink() {
        return Err("Refusing symlinked agent workspace".into());
    }
    Ok(dir)
}
