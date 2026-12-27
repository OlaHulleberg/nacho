use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvGetReq {
    pub namespace: String,
    pub key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvGetRes {
    pub value: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvPutReq {
    pub namespace: String,
    pub key: String,
    pub value: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvDeleteReq {
    pub namespace: String,
    pub key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvListReq {
    pub namespace: String,
    #[serde(default)]
    pub prefix: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvEntry {
    pub key: String,
    pub value: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvListRes {
    pub entries: Vec<KvEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvListKeysReq {
    pub namespace: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvListKeysRes {
    pub keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvListPageReq {
    pub namespace: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvListPageRes {
    pub entries: Vec<KvEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvListSizesReq {
    pub namespace: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvEntrySize {
    pub key: String,
    pub size_bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvListSizesRes {
    pub entries: Vec<KvEntrySize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvListHashesReq {
    pub namespace: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvEntryHash {
    pub key: String,
    pub sha256: String,
    pub size_bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvListHashesRes {
    pub entries: Vec<KvEntryHash>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogAppendReq {
    pub stream: String,
    pub data: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogAppendRes {
    pub seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogReadReq {
    pub stream: String,
    #[serde(default)]
    pub after_seq: u64,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub seq: u64,
    pub data: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogReadRes {
    pub entries: Vec<LogEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NamespaceScopeReq {
    pub namespace: String,
    #[serde(default)]
    pub allow_host: bool,
    #[serde(default)]
    pub allowed_plugins: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NamespaceUnscopeReq {
    pub namespace: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvComparePutReq {
    #[serde(flatten)]
    pub write: KvPutReq,
    pub expected: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogCompareAppendReq {
    pub checkpoint: KvComparePutReq,
    pub append: LogAppendReq,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogCompareAppendBatchReq {
    pub checkpoint: KvComparePutReq,
    pub appends: Vec<LogAppendReq>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogTailReq {
    pub stream: String,
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogTailQuery {
    #[serde(flatten)]
    pub tail: LogTailReq,
    #[serde(default)]
    pub sequence_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_seq: Option<u64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct StorageMeta {
    pub fresh_install: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KvMutation<T> {
    #[serde(flatten)]
    pub request: T,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ephemeral: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease: Option<KvCallLease>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KvCallLease {
    pub on_drop: Option<String>,
    #[serde(default)]
    pub event: serde_json::Value,
}

impl<T> KvMutation<T> {
    pub fn ephemeral(request: T) -> Self {
        Self {
            request,
            ephemeral: true,
            lease: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogPutEntry {
    pub seq: u64,
    pub data: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogComparePutBatchReq {
    #[serde(default)]
    pub checkpoint: Option<KvComparePutReq>,
    pub stream: String,
    pub entries: Vec<LogPutEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LogComparePutBatchRes {
    #[serde(default)]
    pub matched: bool,
    pub inserted: u32,
    pub floor: u64,
}
