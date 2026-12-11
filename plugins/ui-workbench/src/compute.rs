use nacho_contracts::projects::{GitDiffRes, GitStatusRes};
use nacho_contracts::runtime::{
    ComputeSessionReq, ComputeState, ComputeStatus, ListRuntimesRes, PullChangesRes,
    RemoteGitDiffReq, RuntimeTarget,
};
use nacho_contracts::sandbox::SandboxSessionReq;
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes};
use nacho_contracts::ui::{Align, Axis, ButtonVariant, NodeStyle, TextSize, UiNode, UiTone};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json};
use crate::lineage;
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action};

pub(crate) async fn load_status<H: Host>(host: &H, session_id: Option<&str>) -> ComputeStatus {
    let Some(session_id) = session_id else {
        return ComputeStatus::default();
    };
    let req = ComputeSessionReq {
        session_id: session_id.to_owned(),
    };
    call_json::<_, _, ComputeStatus>(host, services::RUNTIMES, "compute_status", &req)
        .await
        .unwrap_or_default()
}

pub(crate) async fn sleep<H: Host>(
    host: &H,
    session_id: &str,
    sandbox: bool,
) -> Result<ComputeStatus, HostError> {
    if sandbox {
        let request = SandboxSessionReq {
            session_id: session_id.to_owned(),
        };
        return call_json(host, services::SANDBOXES, "sleep_compute", &request).await;
    }
    let req = ComputeSessionReq {
        session_id: session_id.to_owned(),
    };
    call_json(host, services::RUNTIMES, "sleep_compute", &req).await
}

pub(crate) async fn pull_changes<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<PullChangesRes, HostError> {
    let req = ComputeSessionReq {
        session_id: session_id.to_owned(),
    };
    call_json(host, services::RUNTIMES, "pull_changes", &req).await
}

pub(crate) async fn remote_git_status<H: Host>(host: &H, session_id: &str) -> GitStatusRes {
    let req = ComputeSessionReq {
        session_id: session_id.to_owned(),
    };
    call_json::<_, _, GitStatusRes>(host, services::RUNTIMES, "remote_git_status", &req)
        .await
        .unwrap_or_default()
}

pub(crate) async fn remote_git_diff<H: Host>(host: &H, session_id: &str, path: &str) -> GitDiffRes {
    let req = RemoteGitDiffReq {
        session_id: session_id.to_owned(),
        path: Some(path.to_owned()),
    };
    call_json::<_, _, GitDiffRes>(host, services::RUNTIMES, "remote_git_diff", &req)
        .await
        .unwrap_or_default()
}

pub(crate) fn is_remote(status: &ComputeStatus) -> bool {
    status.state != ComputeState::None
}

pub(crate) fn is_active(status: &ComputeStatus) -> bool {
    matches!(status.state, ComputeState::Awake | ComputeState::Waking)
}

pub(crate) async fn section<H: Host>(
    host: &H,
    session_id: Option<&str>,
    status: &ComputeStatus,
    remote_dirty: usize,
) -> Option<UiNode> {
    let session_id = session_id?;
    if is_active(status) {
        return Some(container_row(status, remote_dirty, false));
    }
    if status.state == ComputeState::None
        && let Some(sandbox) = active_sandbox(host, session_id).await
    {
        return Some(container_row(&sandbox, 0, true));
    }
    if !command_running(host, session_id).await {
        return None;
    }
    let list: ListRuntimesRes = call_json(host, services::RUNTIMES, "list", &Value::Null)
        .await
        .ok()?;
    let id = if status.runtime_id.is_empty() {
        &list.default_runtime_id
    } else {
        &status.runtime_id
    };
    list.runtimes
        .iter()
        .find(|target| target.id == *id)
        .map(runtime_row)
}

async fn active_sandbox<H: Host>(host: &H, session_id: &str) -> Option<ComputeStatus> {
    let request = SandboxSessionReq {
        session_id: session_id.to_owned(),
    };
    let status: ComputeStatus = call_json(host, services::SANDBOXES, "compute_status", &request)
        .await
        .ok()?;
    (status.session_id == session_id && is_active(&status)).then_some(status)
}

async fn command_running<H: Host>(host: &H, session_id: &str) -> bool {
    let turn = lineage::turn_status(host, session_id).await;
    if !turn.running {
        return false;
    }
    let detail = turn
        .detail
        .as_deref()
        .unwrap_or_default()
        .trim_end_matches(['.', '…']);
    if matches!(
        detail,
        "Running run_command" | "Running code_exec" | "Running command" | "Running code"
    ) {
        return true;
    }
    let request = KvGetReq {
        namespace: "exec_stream".into(),
        key: session_id.to_owned(),
    };
    call_json::<_, _, KvGetRes>(host, services::STORAGE, "kv_get", &request)
        .await
        .ok()
        .and_then(|response| response.value)
        .is_some_and(|value| value["text"].as_str().is_some_and(|s| !s.trim().is_empty()))
}

fn runtime_row(target: &RuntimeTarget) -> UiNode {
    let icon = if target.icon.is_empty() {
        "cpu"
    } else {
        &target.icon
    };
    let title = nodes::row(
        7,
        vec![
            nodes::icon(icon, 15, UiTone::Muted),
            nodes::text(&target.label, TextSize::Sm, UiTone::Default),
        ],
    );
    let status = nodes::row(
        6,
        vec![
            UiNode::StatusDot {
                tone: UiTone::Success,
                size: Some(6),
            },
            nodes::text("Running command", TextSize::Xs, UiTone::Muted),
            nodes::icon("chevron-right", 13, UiTone::Muted),
        ],
    );
    UiNode::Clickable {
        id: "workbench-runtime".into(),
        style: nodes::row_style(),
        active: false,
        service: "service.ui.shell".into(),
        plugin_id: ID.into(),
        action_id: "set_view".into(),
        payload: json!({"view": "settings", "tab": "runtimes"}),
        children: vec![title, status],
        context_menu: Vec::new(),
    }
}

pub(crate) fn pending_changes(status: &ComputeStatus, remote_dirty: usize) -> Option<UiNode> {
    if is_active(status) || !status.can_pull_changes || remote_dirty == 0 {
        return None;
    }
    Some(nodes::boxed(
        nodes::row_style(),
        vec![
            nodes::row(
                7,
                vec![
                    nodes::icon("cloud", 15, UiTone::Muted),
                    nodes::text("Cloud changes", TextSize::Xs, UiTone::Muted),
                ],
            ),
            pull_action(status),
        ],
    ))
}

fn container_row(status: &ComputeStatus, remote_dirty: usize, sandbox: bool) -> UiNode {
    let name = if sandbox { "Sandbox" } else { "Container" };
    let (state, tone) = if status.state == ComputeState::Awake {
        ("Awake", UiTone::Success)
    } else {
        ("Waking", UiTone::Accent)
    };
    let mut text = vec![nodes::text(format!("{name} · {state}"), TextSize::Sm, tone)];
    if let Some(size) = &status.instance_size {
        text.push(nodes::mono(size, TextSize::Xs, UiTone::Muted));
    }
    let title = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(7),
            align: Some(Align::Center),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            nodes::icon("cpu", 15, tone),
            UiNode::Column {
                gap: 2,
                children: text,
            },
        ],
    );
    let mut children = vec![title];
    let actions = section_actions(status, remote_dirty, sandbox);
    if !actions.is_empty() {
        children.push(nodes::row(4, actions));
    }
    nodes::boxed(nodes::row_style(), children)
}

fn pull_action(status: &ComputeStatus) -> UiNode {
    Action::new("compute-pull-changes", SERVICE, "pull_changes")
        .icon("download")
        .label("Pull")
        .tooltip("Pull remote changes to local workspace")
        .variant(ButtonVariant::Ghost)
        .payload(json!({ "session_id": &status.session_id }))
        .build()
}

fn section_actions(status: &ComputeStatus, remote_dirty: usize, sandbox: bool) -> Vec<UiNode> {
    let mut actions = Vec::new();
    if status.can_pull_changes && remote_dirty > 0 {
        actions.push(pull_action(status));
    }
    if status.can_sleep {
        actions.push(
            Action::new("compute-sleep", SERVICE, "sleep_compute")
                .icon("moon")
                .tooltip("Put compute to sleep")
                .variant(ButtonVariant::CompactIcon)
                .payload(json!({ "session_id": &status.session_id, "sandbox": sandbox }))
                .build(),
        );
    }
    actions
}
