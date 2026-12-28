use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::tools::{PendingToolCall, ToolInvocation};
use crate::workspace::FileFingerprint;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecBackendHint {
    #[default]
    Auto,
    Isolate,
    Container,
    LocalWasm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputeTier {
    #[default]
    Small,
    Standard,
    Large,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoHydration {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prerequisites: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub untracked_files: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_epoch: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_head_seq: Option<u64>,
    pub session_id: String,
    pub code: String,
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default)]
    pub workspace_files: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub workspace_deferred: bool,
    #[serde(default)]
    pub backend: ExecBackendHint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute_tier: Option<ComputeTier>,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hydration: Option<RepoHydration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation: Option<ToolInvocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_handle: Option<String>,
}

fn default_language() -> String {
    "js".to_owned()
}

fn default_timeout_ms() -> u64 {
    15_000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_epoch: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_head_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub workspace_committed: bool,
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    #[serde(default)]
    pub file_changes: BTreeMap<String, String>,
    #[serde(default)]
    pub deleted_files: Vec<String>,
    pub backend_used: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<PendingToolCall>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeModeRunReq {
    pub session_id: String,
    pub code: String,
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default)]
    pub backend: ExecBackendHint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute_tier: Option<ComputeTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation: Option<ToolInvocation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeModeRunRes {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub files_modified: Vec<String>,
    pub files_deleted: Vec<String>,
    pub backend_used: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<PendingToolCall>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExecWorkspaceReq {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub expected_hashes: BTreeMap<String, Option<String>>,
    pub session_id: String,
    pub op: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub old_text: Option<String>,
    #[serde(default)]
    pub new_text: Option<String>,
    #[serde(default)]
    pub start_line: Option<u32>,
    #[serde(default)]
    pub end_line: Option<u32>,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    #[serde(default)]
    pub deleted_files: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExecWorkspaceRes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_lines: Option<u32>,
    #[serde(default)]
    pub additions: u32,
    #[serde(default)]
    pub deletions: u32,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    #[serde(default)]
    pub file_sizes: BTreeMap<String, usize>,
    #[serde(default)]
    pub listed: Vec<String>,
    #[serde(default)]
    pub fingerprints: BTreeMap<String, FileFingerprint>,
    #[serde(default)]
    pub modified: Vec<String>,
    #[serde(default)]
    pub deleted: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExecStreamDraft {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(default)]
    pub text: String,
    pub backend: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExecStreams {
    #[serde(flatten)]
    pub primary: ExecStreamDraft,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub others: Vec<ExecStreamDraft>,
}

impl ExecStreams {
    pub fn iter(&self) -> impl Iterator<Item = &ExecStreamDraft> {
        std::iter::once(&self.primary).chain(&self.others)
    }

    pub fn entry(&mut self, call_id: Option<&str>) -> &mut ExecStreamDraft {
        if self.primary.text.is_empty() {
            self.primary.call_id = call_id.map(str::to_owned);
        }
        if self.primary.call_id.as_deref() == call_id {
            return &mut self.primary;
        }
        let index = self
            .others
            .iter()
            .position(|d| d.call_id.as_deref() == call_id);
        match index {
            Some(i) => &mut self.others[i],
            None => self.others.push_mut(ExecStreamDraft {
                call_id: call_id.map(str::to_owned),
                ..Default::default()
            }),
        }
    }

    pub fn remove(&mut self, call_id: Option<&str>) {
        self.others.retain(|d| d.call_id.as_deref() != call_id);
        if self.primary.call_id.as_deref() == call_id {
            self.primary = self.others.pop().unwrap_or_default();
        }
    }
}

#[test]
fn legacy_exec_roundtrip() -> serde_json::Result<()> {
    use serde_json::{from_value, json, to_value};
    let req: ExecRequest = from_value(json!({"session_id":"s","code":"true"}))?;
    let res: ExecResult =
        from_value(json!({"stdout":"","stderr":"","exit_code":0,"backend_used":"local"}))?;
    for value in [to_value(req)?, to_value(res)?] {
        assert!(value.get("workspace_epoch").is_none());
        assert!(value.get("workspace_head_seq").is_none());
    }
    Ok(())
}

pub const MAX_COMMAND_TIMEOUT_MS: u64 = 1_800_000;
pub const MAX_COMMAND_TIMEOUT_SECS: u64 = MAX_COMMAND_TIMEOUT_MS / 1000;
