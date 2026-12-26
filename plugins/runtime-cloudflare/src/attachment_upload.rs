use nacho_contracts::file_store::AttachmentRef;
use serde::{Deserialize, Serialize};

pub(crate) const PART_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
pub(crate) struct UploadPart {
    pub session_id: String,
    pub file: AttachmentRef,
    pub bytes_base64: String,
    pub pending: Option<PendingUpload>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct PendingUpload {
    pub upload_id: String,
    pub etags: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UploadResult {
    Continue(PendingUpload),
    Complete(AttachmentRef),
}
