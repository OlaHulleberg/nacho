use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Symlink,
    Dir,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub kind: EntryKind,
    pub hash: String,
    pub size: u64,
    pub mode: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chunks: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub epoch: u64,
    pub seq: u64,
    pub entries: BTreeMap<String, ManifestEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceOwnerRef {
    pub session_id: String,
    pub epoch: u64,
    pub boot_id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    pub epoch: u64,
    pub head_seq: u64,
    pub boot_id: String,
    pub dirty_count: usize,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceAttachReq {
    pub epoch: u64,
    pub seed_manifest: Option<Manifest>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub overlay: bool,
    #[serde(default)]
    pub deleted_files: Vec<String>,
    #[serde(default)]
    pub git: Option<WorkspaceGitState>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceGitState {
    #[serde(default)]
    pub refs: BTreeMap<String, String>,
    #[serde(default)]
    pub prerequisites: Vec<String>,
    pub git_ref: Option<String>,
    pub head: String,
    pub bundle: Option<ManifestEntry>,
}
pub type WorkspaceAttachRes = WorkspaceInfo;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceChange {
    pub path: String,
    pub entry: Option<ManifestEntry>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceCommit {
    pub epoch: u64,
    pub seq: u64,
    pub parent_seq: u64,
    pub id: String,
    pub actor: String,
    pub reason: String,
    pub created_at_ms: u64,
    pub changes: Vec<WorkspaceChange>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceCommitReq {
    pub reason: String,
    pub actor: String,
    #[serde(default)]
    pub explicit_paths: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceCommitRes {
    pub head_seq: u64,
    pub commit: Option<WorkspaceCommit>,
    pub inline_blobs: BTreeMap<String, Vec<u8>>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceChangesReq {
    #[serde(alias = "since")]
    pub seq: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceChangesRes {
    pub commits: Vec<WorkspaceCommit>,
    pub head_seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceFsRead {
    #[serde(default)]
    pub path: String,
}
pub type WorkspaceFsDelete = WorkspaceFsRead;
pub type WorkspaceFsStat = WorkspaceFsRead;
pub type WorkspaceFsList = WorkspaceFsRead;
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceFsWrite {
    pub path: String,
    #[serde(flatten)]
    pub data: WorkspaceData,
    pub mode: Option<u32>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceFsEdit {
    pub path: String,
    pub old_text: String,
    pub new_text: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceFsReadRes {
    pub content: Option<String>,
    pub bytes: Vec<u8>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceFsStatRes {
    pub kind: EntryKind,
    pub size: u64,
    pub mode: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceFsListRes {
    pub paths: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceFsMutationRes {
    pub ok: bool,
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceData {
    Content(String),
    Bytes(Vec<u8>),
}

pub fn normalize_workspace_path(raw: &str) -> Option<&str> {
    let path = raw
        .strip_prefix("/home/user/workspace/")
        .or_else(|| raw.strip_prefix("/workspace/"))
        .unwrap_or(raw)
        .trim_start_matches("./");
    if path.contains(['\\', '\0'])
        || path.as_bytes().get(1) == Some(&b':')
        || path.split('/').any(|s| matches!(s, "" | "." | ".."))
    {
        return None;
    }
    Some(path)
}
