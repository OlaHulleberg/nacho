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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskMode {
    #[default]
    Async,
    Wait,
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
    pub parent_session_id: String,
    pub task: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub role: TaskRole,
    #[serde(default)]
    pub mode: TaskMode,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskStatusReq {
    pub task_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskStatusRes {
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
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListTaskViewsRes {
    #[serde(default)]
    pub tasks: Vec<TaskView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchThreadReq {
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
    #[serde(default)]
    pub mode: TaskMode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchThreadRes {
    pub session: SessionMeta,
    pub started: bool,
    #[serde(default)]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadThreadReq {
    pub thread_id: String,
    #[serde(default)]
    pub after_seq: u64,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadThreadRes {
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
    #[serde(default)]
    pub wait: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendThreadRes {
    pub thread_id: String,
    pub dispatched: bool,
    #[serde(default)]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaitThreadReq {
    pub thread_id: String,
    #[serde(default)]
    pub until_delegated_work_settled: bool,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaitThreadRes {
    pub thread_id: String,
    pub settled: bool,
    pub running: bool,
    pub active_children: usize,
    #[serde(default)]
    pub summary: Option<String>,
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

#[cfg(test)]
mod tests {
    use super::{DelegatedTask, TaskMode, TaskRole, TaskView, WorkState, WorkspaceIsolation};
    use serde_json::json;

    #[test]
    fn delegated_task_timestamps_are_backward_compatible() {
        let legacy = json!({
            "task_id": "task-1",
            "parent_session_id": "root",
            "child_session_id": "sub-1",
            "title": "Legacy task",
            "role": "general",
            "task": "Do work",
            "depth": 1,
            "work_state": "working",
            "created_seq": 1,
            "updated_seq": 1
        });
        let task: DelegatedTask = serde_json::from_value(legacy.clone()).expect("legacy task");
        assert_eq!(task.started_at_ms, None);
        assert_eq!(task.finished_at_ms, None);
        assert_eq!(task.role, TaskRole::General);
        assert_eq!(task.isolation, WorkspaceIsolation::Shared);
        assert!(!task.delivered);
        let encoded = serde_json::to_value(&task).expect("encoded task");
        assert!(encoded.get("started_at_ms").is_none());
        assert!(encoded.get("finished_at_ms").is_none());
        let round_trip: DelegatedTask = serde_json::from_value(encoded).expect("round trip");
        assert_eq!(round_trip.task_id, "task-1");
        assert_eq!(round_trip.work_state, WorkState::Working);
        let with_stamps: DelegatedTask = serde_json::from_value(json!({
            "task_id": "task-2",
            "parent_session_id": "root",
            "child_session_id": "sub-2",
            "title": "Stamped task",
            "role": "research",
            "task": "Do work",
            "depth": 1,
            "work_state": "result_available",
            "started_at_ms": 100,
            "finished_at_ms": 200,
            "created_seq": 2,
            "updated_seq": 3
        }))
        .expect("stamped task");
        assert_eq!(with_stamps.started_at_ms, Some(100));
        assert_eq!(with_stamps.finished_at_ms, Some(200));
    }

    #[test]
    fn task_view_round_trips_with_optional_fields() {
        let view = TaskView {
            task_id: "task-1".to_owned(),
            parent_session_id: "root".to_owned(),
            child_session_id: "sub-1".to_owned(),
            title: "Review".to_owned(),
            work_state: WorkState::Failed,
            provider_id: Some("acp_claude".to_owned()),
            model: Some("claude-sonnet".to_owned()),
            reasoning_effort: Some(super::ReasoningEffort::Low),
            summary: None,
            error: Some("boom".to_owned()),
            started_at_ms: Some(10),
            finished_at_ms: Some(20),
            revision: 4,
        };
        let encoded = serde_json::to_value(&view).expect("encoded view");
        assert!(encoded.get("summary").is_none());
        let decoded: TaskView = serde_json::from_value(encoded).expect("decoded view");
        assert_eq!(decoded, view);
        let mode: TaskMode = serde_json::from_value(json!("async")).expect("mode");
        assert_eq!(mode, TaskMode::Async);
    }
}
