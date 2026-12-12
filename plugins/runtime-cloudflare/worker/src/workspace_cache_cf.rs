use std::collections::BTreeMap;

use nacho_contracts::exec::RepoHydration;
use nacho_contracts::services;
use nacho_contracts::workspace::{SnapshotReq, SnapshotRes};
use nacho_kernel::{Kernel, KernelError, Payload};
use serde::{Deserialize, Serialize};
use serde_json::json;
use worker::{Env, SqlStorage, SqlStorageValue};

const R2_BINDING: &str = "NACHO_STORAGE";
const CACHE_PREFIX: &str = "workspace-cache";
const MAX_CACHE_BYTES: usize = 20 * 1024 * 1024;
const SQL_BATCH_ROWS: usize = 25;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedWorkspace {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hydration: Option<RepoHydration>,
    #[serde(default)]
    files: BTreeMap<String, String>,
}

fn cache_object_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 160 {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'))
    {
        return None;
    }
    Some(format!("{CACHE_PREFIX}/{trimmed}.json"))
}

fn is_safe_vfs_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.starts_with('\\')
        && !path.split(['/', '\\']).any(|seg| seg == "..")
}

pub(crate) fn write_vfs_batch(
    sql: &SqlStorage,
    session_id: &str,
    files: &BTreeMap<String, String>,
) -> Result<usize, KernelError> {
    write_batch(sql, &format!("vfs:{session_id}"), files)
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

pub(crate) async fn restore_cache(
    env: &Env,
    sql: &SqlStorage,
    kernel: &Kernel,
    session_id: &str,
    cache_key: &str,
) -> Result<bool, KernelError> {
    let Some(object_key) = cache_object_key(cache_key) else {
        return Ok(false);
    };
    let Ok(bucket) = env.bucket(R2_BINDING) else {
        return Ok(false);
    };
    let Ok(Some(obj)) = bucket.get(&object_key).execute().await else {
        return Ok(false);
    };
    let Some(body) = obj.body() else {
        return Ok(false);
    };
    let Ok(bytes) = body.bytes().await else {
        return Ok(false);
    };
    let Ok(cached) = serde_json::from_slice::<CachedWorkspace>(&bytes) else {
        return Ok(false);
    };
    if let Some(hydration) = cached.hydration {
        let payload = json!({
            "session_id": session_id,
            "hydration": hydration,
        });
        let _ = kernel
            .call_service(
                services::WORKSPACE,
                "set_hydration",
                Payload::json(&payload)?,
            )
            .await?;
    }
    let _ = write_vfs_batch(sql, session_id, &cached.files)?;
    Ok(true)
}

pub(crate) async fn save_cache(
    env: &Env,
    kernel: &Kernel,
    session_id: &str,
    cache_key: &str,
) -> Result<bool, KernelError> {
    let Some(object_key) = cache_object_key(cache_key) else {
        return Ok(false);
    };
    let Ok(bucket) = env.bucket(R2_BINDING) else {
        return Ok(false);
    };
    let snap_req = SnapshotReq {
        session_id: session_id.to_owned(),
    };
    let snap_out = kernel
        .call_service(services::WORKSPACE, "snapshot", Payload::json(&snap_req)?)
        .await?;
    let snap: SnapshotRes = snap_out.parse_json()?;
    let hyd_req = json!({ "session_id": session_id });
    let hydration = kernel
        .call_service(
            services::WORKSPACE,
            "get_hydration",
            Payload::json(&hyd_req)?,
        )
        .await
        .ok()
        .and_then(|out| out.parse_json::<Option<RepoHydration>>().ok())
        .flatten();
    let payload = CachedWorkspace {
        hydration,
        files: snap.files,
    };
    let Ok(bytes) = serde_json::to_vec(&payload) else {
        return Ok(false);
    };
    if bytes.len() > MAX_CACHE_BYTES {
        return Ok(false);
    }
    Ok(bucket.put(&object_key, bytes).execute().await.is_ok())
}
