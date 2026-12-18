use std::collections::{BTreeMap, BTreeSet};

use nacho_contracts::projects::SearchHit;
use nacho_contracts::workspace::FileFingerprint;
use nacho_contracts::services;
use nacho_contracts::storage::{
    KvDeleteReq, KvGetReq, KvGetRes, KvListHashesReq, KvListHashesRes, KvListKeysReq,
    KvListKeysRes, KvListPageReq, KvListPageRes, KvListSizesReq, KvListSizesRes, KvPutReq,
};
use serde_json::Value;

use crate::host::{Host, HostError, call_json, call_void};

const KEY_PAGE: usize = 1024;
const VALUE_PAGE: usize = 32;
const SEARCH_PAGE: usize = 16;
const HASH_PAGE: usize = 64;
const DEFAULT_SEARCH_LIMIT: usize = 200;
const MAX_SEARCH_LIMIT: usize = 1000;

pub(crate) struct CommitReport {
    pub modified: Vec<String>,
    pub deleted: Vec<String>,
}

pub(crate) fn namespace(session_id: &str) -> String {
    format!("vfs:{session_id}")
}

pub(crate) fn validate_path(path: &str) -> Result<(), HostError> {
    let unsafe_path = path.is_empty()
        || path.starts_with('/')
        || path.starts_with('\\')
        || path.split(['/', '\\']).any(|segment| segment == "..");
    if unsafe_path {
        return Err(HostError::new(
            "invalid_path",
            format!("unsafe workspace path: {path}"),
        ));
    }
    Ok(())
}

pub(crate) async fn read<H: Host>(
    host: &H,
    session_id: &str,
    path: &str,
) -> Result<Option<String>, HostError> {
    validate_path(path)?;
    let request = KvGetReq {
        namespace: namespace(session_id),
        key: path.to_owned(),
    };
    let response: KvGetRes = call_json(host, services::STORAGE, "kv_get", &request).await?;
    Ok(response.value.and_then(string_value))
}

pub(crate) async fn read_many<H: Host>(
    host: &H,
    session_id: &str,
    paths: &[String],
) -> Result<BTreeMap<String, String>, HostError> {
    let mut files = BTreeMap::new();
    for path in paths {
        if let Some(content) = read(host, session_id, path).await? {
            files.insert(path.clone(), content);
        }
    }
    Ok(files)
}

pub(crate) async fn write<H: Host>(
    host: &H,
    session_id: &str,
    path: &str,
    content: &str,
) -> Result<(), HostError> {
    validate_path(path)?;
    let request = KvPutReq {
        namespace: namespace(session_id),
        key: path.to_owned(),
        value: Value::String(content.to_owned()),
    };
    call_void(host, services::STORAGE, "kv_put", &request).await
}

pub(crate) async fn remove<H: Host>(
    host: &H,
    session_id: &str,
    path: &str,
) -> Result<(), HostError> {
    validate_path(path)?;
    let request = KvDeleteReq {
        namespace: namespace(session_id),
        key: path.to_owned(),
    };
    call_void(host, services::STORAGE, "kv_delete", &request).await
}

pub(crate) async fn list<H: Host>(
    host: &H,
    session_id: &str,
    prefix: &str,
) -> Result<Vec<String>, HostError> {
    let mut paths = BTreeSet::new();
    let mut after = None;
    loop {
        let request = KvListKeysReq {
            namespace: namespace(session_id),
            prefix: prefix.to_owned(),
            after,
            limit: Some(KEY_PAGE),
        };
        let response: KvListKeysRes =
            call_json(host, services::STORAGE, "kv_list_keys", &request).await?;
        paths.extend(response.keys);
        match response.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    Ok(paths.into_iter().collect())
}

pub(crate) async fn snapshot<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<BTreeMap<String, String>, HostError> {
    let mut files = BTreeMap::new();
    let mut after = None;
    loop {
        let response = list_page(host, session_id, "", after, VALUE_PAGE).await?;
        files.extend(
            response
                .entries
                .into_iter()
                .filter_map(|entry| string_value(entry.value).map(|content| (entry.key, content))),
        );
        match response.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    Ok(files)
}

pub(crate) async fn file_sizes<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<BTreeMap<String, usize>, HostError> {
    let mut sizes = BTreeMap::new();
    let mut after = None;
    loop {
        let request = KvListSizesReq {
            namespace: namespace(session_id),
            prefix: String::new(),
            after,
            limit: Some(KEY_PAGE),
        };
        let response: KvListSizesRes =
            call_json(host, services::STORAGE, "kv_list_sizes", &request).await?;
        sizes.extend(
            response
                .entries
                .into_iter()
                .map(|entry| (entry.key, entry.size_bytes)),
        );
        match response.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    Ok(sizes)
}

pub(crate) async fn fingerprints<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<BTreeMap<String, FileFingerprint>, HostError> {
    let mut files = BTreeMap::new();
    let mut after = None;
    loop {
        let request = KvListHashesReq {
            namespace: namespace(session_id),
            prefix: String::new(),
            after,
            limit: Some(HASH_PAGE),
        };
        let response: KvListHashesRes =
            call_json(host, services::STORAGE, "kv_list_hashes", &request).await?;
        files.extend(response.entries.into_iter().map(|entry| {
            (
                entry.key,
                FileFingerprint {
                    sha256: entry.sha256,
                    size: entry.size_bytes,
                },
            )
        }));
        match response.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    Ok(files)
}

pub(crate) async fn search<H: Host>(
    host: &H,
    session_id: &str,
    prefix: &str,
    query: &str,
    limit: Option<usize>,
) -> Result<Vec<SearchHit>, HostError> {
    let limit = limit
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_SEARCH_LIMIT);
    let needle = query.to_lowercase();
    let mut hits = Vec::new();
    let mut after = None;
    loop {
        let response = list_page(host, session_id, prefix, after, SEARCH_PAGE).await?;
        for entry in response.entries {
            let Some(content) = string_value(entry.value) else {
                continue;
            };
            for (index, line) in content.lines().enumerate() {
                if line.to_lowercase().contains(&needle) {
                    hits.push(SearchHit {
                        path: entry.key.clone(),
                        line_no: index as u32 + 1,
                        line: line.to_owned(),
                    });
                    if hits.len() >= limit {
                        return Ok(hits);
                    }
                }
            }
        }
        match response.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    Ok(hits)
}

async fn list_page<H: Host>(
    host: &H,
    session_id: &str,
    prefix: &str,
    after: Option<String>,
    limit: usize,
) -> Result<KvListPageRes, HostError> {
    let request = KvListPageReq {
        namespace: namespace(session_id),
        prefix: prefix.to_owned(),
        after,
        limit: Some(limit),
    };
    call_json(host, services::STORAGE, "kv_list_page", &request).await
}

pub(crate) async fn commit<H: Host>(
    host: &H,
    session_id: &str,
    changes: BTreeMap<String, String>,
    deleted: Vec<String>,
) -> Result<CommitReport, HostError> {
    let mut modified = Vec::with_capacity(changes.len());
    for (path, content) in &changes {
        write(host, session_id, path, content).await?;
        modified.push(path.clone());
    }
    let deleted = deleted.into_iter().collect::<BTreeSet<_>>();
    for path in &deleted {
        remove(host, session_id, path).await?;
    }
    Ok(CommitReport {
        modified,
        deleted: deleted.into_iter().collect(),
    })
}

fn string_value(value: Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}
