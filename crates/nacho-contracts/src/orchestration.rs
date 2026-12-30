use crate::llm::{PermissionMode, ReasoningEffort};
use crate::session::{SessionEvent, SessionMeta};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskRole {
    Implementation,
    Research,
    Review,
    Design,
    Test,
    #[default]
    General,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkState {
    Working,
    WaitingForChildren,
    ResultAvailable,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadSendMode {
    #[default]
    Auto,
    Queue,
    Restart,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceIsolation {
    #[default]
    Shared,
    Worktree,
    Sandbox,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DelegatedTask {
    pub task_id: String,
    pub parent_session_id: String,
    pub child_session_id: String,
    pub title: String,
    pub role: TaskRole,
    pub task: String,
    pub depth: u32,
    pub work_state: WorkState,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default)]
    pub runtime_id: Option<String>,
    #[serde(default)]
    pub isolation: WorkspaceIsolation,
    #[serde(default)]
    pub worktree_path: Option<String>,
    #[serde(default)]
    pub worktree_branch: Option<String>,
    #[serde(default)]
    pub delivered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<u64>,
    pub created_seq: u64,
    pub updated_seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DelegateTaskReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone_id: Option<String>,
    pub parent_session_id: String,
    pub task: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub role: TaskRole,
    #[serde(default)]
    pub isolation: WorkspaceIsolation,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default)]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default)]
    pub runtime_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DelegateTaskRes {
    pub task: DelegatedTask,
    pub next: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskStatusReq {
    #[serde(default)]
    pub full: bool,
    #[serde(default)]
    pub max_chars: Option<usize>,
    pub task_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskStatusRes {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub summary_truncated: bool,
    pub task: DelegatedTask,
    pub active_children: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskCancelReq {
    pub task_id: String,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskCancelRes {
    pub task: DelegatedTask,
    pub cancelled_descendants: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListTasksReq {
    #[serde(default)]
    pub parent_session_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ListTasksRes {
    pub tasks: Vec<DelegatedTask>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListTaskViewsReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskView {
    #[serde(default)]
    pub created_seq: u64,
    pub task_id: String,
    pub parent_session_id: String,
    pub child_session_id: String,
    pub title: String,
    pub work_state: WorkState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<u64>,
    #[serde(default)]
    pub revision: u64,
    #[serde(default, flatten)]
    pub context: TaskContext,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<TaskRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<WorkspaceIsolation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
}

impl From<&DelegatedTask> for TaskContext {
    fn from(task: &DelegatedTask) -> Self {
        Self {
            role: Some(task.role),
            task: Some(task.task.clone()),
            permission_mode: task.permission_mode,
            runtime_id: task.runtime_id.clone(),
            isolation: Some(task.isolation),
            worktree_path: task.worktree_path.clone(),
            worktree_branch: task.worktree_branch.clone(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListTaskViewsRes {
    #[serde(default)]
    pub tasks: Vec<TaskView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchThreadReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone_id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub caller_session_id: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default)]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default)]
    pub runtime_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchThreadRes {
    pub session: SessionMeta,
    pub started: bool,
    #[serde(default)]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReadThreadReq {
    #[serde(default)]
    pub full: bool,
    #[serde(default)]
    pub max_chars: Option<usize>,
    #[serde(default)]
    pub max_bytes: Option<usize>,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_seq: Option<u64>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReadThreadPage {
    pub returned: usize,
    pub has_older: bool,
    pub has_newer: bool,
    pub next_before_seq: Option<u64>,
    pub next_after_seq: Option<u64>,
    #[serde(flatten)]
    pub truncation: ThreadTruncation,
    pub truncated_strings: usize,
    pub omitted_chars: usize,
    pub bytes: usize,
    pub budget_bytes: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ThreadTruncation {
    pub truncated: bool,
    pub omitted_events: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadThreadRes {
    #[serde(default)]
    pub page: ReadThreadPage,
    pub session: Option<SessionMeta>,
    pub events: Vec<SessionEvent>,
    pub running: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetThreadArchivedReq {
    pub thread_id: String,
    pub archived: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetThreadArchivedRes {
    pub thread_id: String,
    pub archived: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendThreadReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<crate::agent::AutomationSource>,
    pub thread_id: String,
    pub message: String,
    #[serde(default)]
    pub mode: ThreadSendMode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendThreadRes {
    pub thread_id: String,
    pub dispatched: bool,
    #[serde(default)]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WaitThreadReq {
    #[serde(default)]
    pub full: bool,
    #[serde(default)]
    pub max_chars: Option<usize>,
    pub thread_id: String,
    #[serde(default)]
    pub until_delegated_work_settled: bool,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaitThreadRes {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub summary_truncated: bool,
    pub thread_id: String,
    pub settled: bool,
    #[serde(flatten)]
    pub activity: ThreadActivity,
    #[serde(default)]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ThreadActivity {
    pub running: bool,
    pub active_children: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OrchestratorCapabilitiesReq {
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub provider_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrchestratorCapabilitiesRes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_reasoning_effort: Option<ReasoningEffort>,
    pub inherited_permission_mode: PermissionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_runtime_id: Option<String>,
    pub providers: Vec<OrchestratorProviderCap>,
    pub runtimes: Vec<OrchestratorRuntimeCap>,
    pub isolation_modes: Vec<WorkspaceIsolation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrchestratorProviderCap {
    pub provider_id: String,
    pub label: String,
    pub protocol: String,
    pub ready: bool,
    pub models: Vec<OrchestratorModelCap>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub omitted_models: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permission_modes: Vec<PermissionMode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrchestratorModelCap {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning_levels: Vec<ReasoningEffort>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrchestratorRuntimeCap {
    pub id: String,
    pub label: String,
    pub status: String,
}

fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}
