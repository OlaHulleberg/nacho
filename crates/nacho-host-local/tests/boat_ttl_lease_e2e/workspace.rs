use super::*;
use std::fs;
use std::path::{Path as Disk, PathBuf};

#[path = "workspace/upload.rs"]
mod upload;

pub(super) struct Temp(pub(super) PathBuf);

impl Temp {
    pub(super) fn new() -> Result<Self, Box<dyn Error>> {
        let root = std::env::temp_dir().join(format!("workspace-{}", getrandom::u64()?));
        fs::create_dir(&root)?;
        Ok(Self(root))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn owner_response(cmd: &str) -> Value {
    if cmd.contains("--version") {
        json!({"version":"test","capabilities":["workspace_v2"]})
    } else if cmd.contains(" rpc commit ") {
        json!({"head_seq":0,"commit":null,"inline_blobs":{}})
    } else {
        json!({"epoch":1,"boot_id":"boot1","head_seq":0,"dirty_count":0})
    }
}
