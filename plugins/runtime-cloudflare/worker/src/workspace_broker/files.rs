use super::*;
use crate::workspace_ops as ops;
use nacho_contracts::exec::{ExecWorkspaceReq, ExecWorkspaceRes};
use nacho_kernel::KernelError;
use serde_json::{Value, json};

pub(super) fn request(
    q: &ExecWorkspaceReq,
    epoch: u64,
) -> std::result::Result<(&'static str, Value), KernelError> {
    let path = q.path.as_deref().unwrap_or_default();
    let method = match q.op.as_str() {
        "write_file" => "fs/write",
        "edit_file" => "fs/edit",
        "delete_file" => "fs/delete",
        "stat" => "fs/stat",
        "read_file" => "fs/read",
        "list_files" => "fs/list",
        "commit" => "fs/apply_batch",
        _ => return Err(KernelError::plugin("unknown_method", &q.op)),
    };
    if method == "fs/apply_batch" {
        ops::validate_commit_paths(&q.files, &q.deleted_files)?;
    } else if method == "fs/list" {
        if !q.prefix.is_empty() {
            ops::validate_workspace_path(q.prefix.trim_end_matches('/'))?;
        }
    } else {
        ops::validate_workspace_path(path)?;
    }
    let mut body = json!(q);
    body["epoch"] = json!(epoch);
    body["path"] = json!(path);
    body["recursive"] = json!(true);
    body["text_only"] = json!(true);
    Ok((method, body))
}

pub(super) fn response(
    q: &ExecWorkspaceReq,
    v: Value,
    previous: &str,
) -> std::result::Result<ExecWorkspaceRes, KernelError> {
    let path = q.path.as_deref().unwrap_or_default();
    let mut out = ExecWorkspaceRes::default();
    if let Some(code) = v["error_code"].as_str() {
        return Err(KernelError::plugin(code, code));
    }
    match q.op.as_str() {
        "read_file" if v["missing"] != true => {
            let text = v["content"]
                .as_str()
                .ok_or_else(|| KernelError::plugin("binary_file", "Not a text file"))?;
            return ops::read_file_response(path, Some(text), q.start_line, q.end_line);
        }
        "stat" => {
            out.file_sizes
                .insert(path.into(), v["size"].as_u64().unwrap_or_default() as usize);
        }
        "list_files" => {
            let mut list = ops::list_files_response(
                serde_json::from_value(v["paths"].clone())
                    .map_err(|e| KernelError::plugin("workspace_owner", err(e)))?,
                &q.prefix,
            );
            list.file_sizes = serde_json::from_value(v["sizes"].clone()).unwrap_or_default();
            return Ok(list);
        }
        "write_file" => {
            return ops::write_file_response(
                path,
                previous,
                q.content.as_deref().unwrap_or_default(),
            );
        }
        "edit_file" => {
            let old = q.old_text.as_deref().unwrap_or_default();
            out =
                ops::edit_file_response(path, old, old, q.new_text.as_deref().unwrap_or_default())?;
            out.content = v["content"].as_str().map(str::to_owned);
        }
        "commit" => {
            out.modified = q.files.keys().cloned().collect();
            out.deleted.clone_from(&q.deleted_files);
        }
        _ => {}
    }
    Ok(out)
}
