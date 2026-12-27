pub use nacho_contracts::workspace::*;

use crate::{WorkspaceEngine, apply::validate, invalid};
use serde_json::{Value, from_value, json};
use std::{collections::BTreeMap, io};

#[derive(serde::Deserialize)]
struct Batch {
    #[serde(default)]
    files: BTreeMap<String, String>,
    #[serde(default)]
    deleted_files: Vec<String>,
    device: Option<String>,
}
impl WorkspaceEngine {
    pub fn fs_rpc(&mut self, method: &str, q: Value) -> io::Result<Value> {
        let epoch = q["epoch"].as_u64();
        if epoch.is_some_and(|v| v != self.manifest().epoch || v == 0) {
            return Err(invalid("stale_epoch"));
        }
        let path = q["path"].as_str().unwrap_or_default().to_owned();
        let mut paths = vec![path.clone()];
        let mut response = json!({"ok":true});
        match method {
            "fs/read" => {
                return self.read_response(&path, q["text_only"] == true, q["bounded"] == true);
            }
            "fs/stat" => return Ok(serde_json::to_value(self.fs.fs_stat(&path)?)?),
            "fs/list" if q["recursive"] == true => {
                let paths = self
                    .manifest()
                    .entries
                    .iter()
                    .filter(|(_, e)| e.kind == EntryKind::File)
                    .map(|(p, _)| p)
                    .collect::<Vec<_>>();
                return Ok(json!({"paths":paths}));
            }
            "fs/list" => return Ok(json!({"paths":self.fs.fs_list(&path)?})),
            "fs/delete" => self.fs.fs_delete(&path)?,
            "fs/write" => {
                let w: WorkspaceFsWrite = from_value(q)?;
                let bytes = match w.data {
                    WorkspaceData::Content(s) => s.into_bytes(),
                    WorkspaceData::Bytes(b) => b,
                };
                self.fs.fs_write(&path, &bytes, w.mode)?;
            }
            "fs/edit" => {
                let edit: WorkspaceFsEdit = from_value(q)?;
                let text = String::from_utf8(self.fs.fs_read(&path)?)
                    .map_err(|_| invalid("binary_file"))?;
                if !text.contains(&edit.old_text) {
                    return Ok(json!({"ok":false,"error_code":"old_text_not_found"}));
                }
                let updated = text.replacen(&edit.old_text, &edit.new_text, 1);
                self.fs.fs_write(&path, updated.as_bytes(), None)?;
                response["content"] = json!(updated);
            }
            "fs/apply_batch" => paths = self.apply_batch(from_value(q)?)?,
            _ => return Err(invalid("unknown_method")),
        }
        if epoch.is_some() {
            response["journal"] = serde_json::to_value(self.commit(method, "workspace", paths)?)?;
        }
        Ok(response)
    }
    fn read_response(&self, path: &str, text_only: bool, bounded: bool) -> io::Result<Value> {
        if bounded && self.fs.fs_stat(path)?.size > 4 * 1024 * 1024 {
            return Err(invalid("file_too_large"));
        }
        if text_only {
            match self.fs.fs_stat(path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    return Ok(json!({"missing":true}));
                }
                Ok(s) if s.size > 2 * 1024 * 1024 => {
                    return Ok(json!({"error_code":"file_too_large"}));
                }
                other => {
                    other?;
                }
            }
        }
        let bytes = self.fs.fs_read(path)?;
        let text = std::str::from_utf8(&bytes).ok();
        if text_only {
            return Ok(json!({"content":text}));
        }
        Ok(json!({"content":text,"bytes":bytes}))
    }
    fn apply_batch(&self, b: Batch) -> io::Result<Vec<String>> {
        let paths: Vec<_> = b.files.keys().chain(&b.deleted_files).cloned().collect();
        for path in &paths {
            validate(path)?;
        }
        if let Some(device) = b.device.as_deref() {
            validate(device)?;
            if device.contains('/') {
                return Err(invalid("invalid device"));
            }
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            for path in &paths {
                let data = match self.fs.fs_read(path) {
                    Ok(bytes) => bytes,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                };
                if b.files.get(path).is_some_and(|s| s.as_bytes() == data) {
                    continue;
                }
                self.fs.fs_write(
                    &format!(".nacho/conflicts/{device}/{ts}/{path}"),
                    &data,
                    None,
                )?;
            }
        }
        for path in b.deleted_files {
            self.fs.fs_delete(&path)?;
        }
        for (path, text) in b.files {
            self.fs.fs_write(&path, text.as_bytes(), None)?;
        }
        Ok(paths)
    }
}
