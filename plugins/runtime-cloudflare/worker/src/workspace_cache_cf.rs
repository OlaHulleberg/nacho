use std::collections::BTreeMap;

use nacho_kernel::KernelError;
use worker::{SqlStorage, SqlStorageValue};

const SQL_BATCH_ROWS: usize = 25;

fn is_safe_vfs_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.starts_with('\\')
        && !path.split(['/', '\\']).any(|seg| seg == "..")
}

pub(crate) fn write_batch(
    sql: &SqlStorage,
    namespace: &str,
    files: &BTreeMap<String, String>,
) -> Result<usize, KernelError> {
    let entries: Vec<(&String, &String)> = files
        .iter()
        .filter(|(path, _)| is_safe_vfs_path(path))
        .collect();
    let mut written = 0_usize;
    for chunk in entries.chunks(SQL_BATCH_ROWS) {
        let mut query = String::from("INSERT INTO kv (namespace, key, value) VALUES ");
        let mut bindings: Vec<SqlStorageValue> = Vec::with_capacity(chunk.len() * 3);
        for (idx, (path, content)) in chunk.iter().enumerate() {
            if idx > 0 {
                query.push(',');
            }
            query.push_str("(?,?,?)");
            let encoded = serde_json::to_string(content)
                .map_err(|err| KernelError::Serialization(err.to_string()))?;
            bindings.push(namespace.into());
            bindings.push((*path).clone().into());
            bindings.push(encoded.into());
        }
        query.push_str(" ON CONFLICT (namespace, key) DO UPDATE SET value = excluded.value");
        sql.exec(&query, bindings)
            .map_err(|err| KernelError::plugin("storage", err.to_string()))?;
        written += chunk.len();
    }
    Ok(written)
}
