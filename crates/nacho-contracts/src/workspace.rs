use std::collections::BTreeMap;
use serde::{Deserialize, Serialize};

use crate::projects::SearchHit;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadFileReq {
    pub session_id: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadFileRes {
    pub content: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteFileReq {
    pub session_id: String,
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteFileReq {
    pub session_id: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListFilesReq {
    pub session_id: String,
    #[serde(default)]
    pub prefix: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListFilesRes {
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotReq {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotRes {
    pub files: BTreeMap<String, String>,
}


#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchFilesReq {
    pub session_id: String,
    pub query: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchFilesRes {
    pub hits: Vec<SearchHit>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadFilesReq {
    pub session_id: String,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadFilesRes {
    pub files: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileSizesRes {
    pub files: BTreeMap<String, usize>,
}


#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileFingerprint {
    pub sha256: String,
    pub size: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileFingerprintsRes {
    pub files: BTreeMap<String, FileFingerprint>,
}
