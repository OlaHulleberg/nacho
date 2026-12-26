use serde::{Deserialize, Serialize};

pub const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;
pub const MAX_INLINE_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
pub const MAX_INLINE_IMAGES: usize = 10;
pub const INLINE_IMAGE_MIMES: &[&str] = &[
    "image/png",
    "image/jpeg",
    "image/jpg",
    "image/webp",
    "image/gif",
];
pub const MAX_INLINE_OUTPUT_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_OUTPUT_FILE_BYTES: u64 = 512 * 1024 * 1024;
pub const DEFAULT_RETENTION_DAYS: u64 = 30;
pub const RETENTION_DAYS: [u64; 4] = [7, 30, 90, 365];
pub const OUTPUT_CHANGES: &str = "session_output_changes";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputChange {
    pub session_id: String,
    pub holder: String,
    pub ids: Vec<String>,
    pub release: bool,
    pub root: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadOutputFileReq {
    pub session_id: String,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDownload {
    pub file: AttachmentRef,
    #[serde(flatten)]
    pub content: DownloadContent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadContent {
    BytesBase64(String),
    DownloadUrl(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputObject {
    pub key: String,
    pub etag: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentRef {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentMeta {
    pub id: String,
    pub scope_id: String,
    pub name: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub created_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PutFileReq {
    pub scope_id: String,
    pub name: String,
    pub mime_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetMetaReq {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolveLocalReq {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolveLocalRes {
    pub host_path: String,
    pub name: String,
    pub mime_type: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolveForSessionReq {
    pub id: String,
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolveForSessionRes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_path: Option<String>,
    pub name: String,
    pub mime_type: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadChunkReq {
    pub session_id: String,
    pub file: AttachmentRef,
    pub offset: u64,
    pub length: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadBytesReq {
    pub id: String,
    pub max_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadBytesRes {
    pub bytes_base64: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteFileReq {
    pub id: String,
}
