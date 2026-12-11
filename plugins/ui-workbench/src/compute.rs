use nacho_contracts::projects::{GitDiffRes, GitStatusRes};
use nacho_contracts::runtime::{
    ComputeSessionReq, ComputeState, ComputeStatus, PullChangesRes, RemoteGitDiffReq,
};
use nacho_contracts::services;
use nacho_contracts::ui::{Align, Axis, ButtonVariant, Justify, NodeStyle, TextSize, UiNode, UiTone};
use serde_json::json;

use crate::host::{Host, HostError, call_json};
use crate::manifest::SERVICE;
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

pub(crate) async fn sleep<H: Host>(host: &H, session_id: &str) -> Result<ComputeStatus, HostError> {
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

pub(crate) async fn remote_git_diff<H: Host>(
    host: &H,
    session_id: &str,
    path: &str,
) -> GitDiffRes {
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

pub(crate) fn is_visible(status: &ComputeStatus, remote_dirty: usize) -> bool {
    is_active(status) || (status.can_pull_changes && remote_dirty > 0)
}

pub(crate) fn section(status: &ComputeStatus, remote_dirty: usize) -> UiNode {
    let left_items = section_left(status);
    let actions = section_actions(status, remote_dirty);
    let mut row_items = vec![nodes::row(6, left_items)];
    if !actions.is_empty() {
        row_items.push(nodes::row(4, actions));
    }
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            padding_x: Some(8),
            padding_y: Some(4),
            gap: Some(6),
            ..NodeStyle::default()
        },
        row_items,
    )
}

fn section_left(status: &ComputeStatus) -> Vec<UiNode> {
    if !is_active(status) {
        return vec![
            nodes::icon("cloud", 13, UiTone::Muted),
            nodes::text("Cloud changes", TextSize::Xs, UiTone::Muted),
        ];
    }
    let (label, tone, icon) = state_meta(status);
    let mut items = vec![
        nodes::icon(icon, 13, tone),
        nodes::text(label, TextSize::Xs, tone),
    ];
    if let Some(size) = &status.instance_size {
        items.push(nodes::mono(size, TextSize::Xs, UiTone::Muted));
    }
    items
}

fn section_actions(status: &ComputeStatus, remote_dirty: usize) -> Vec<UiNode> {
    let mut actions = Vec::new();
    if status.can_pull_changes && remote_dirty > 0 {
        actions.push(
            Action::new("compute-pull-changes", SERVICE, "pull_changes")
                .icon("download")
                .label("Pull")
                .tooltip("Pull remote changes to local workspace")
                .variant(ButtonVariant::Ghost)
                .payload(json!({ "session_id": &status.session_id }))
                .build(),
        );
    }
    if is_active(status) && status.can_sleep {
        actions.push(
            Action::new("compute-sleep", SERVICE, "sleep_compute")
                .icon("moon")
                .label("Sleep")
                .tooltip("Sleep remote build container")
                .variant(ButtonVariant::Ghost)
                .payload(json!({ "session_id": &status.session_id }))
                .build(),
        );
    }
    actions
}

fn state_meta(status: &ComputeStatus) -> (&'static str, UiTone, &'static str) {
    match status.state {
        ComputeState::Awake => ("Container · Awake", UiTone::Success, "cpu"),
        ComputeState::Waking => ("Container · Waking", UiTone::Accent, "cpu"),
        ComputeState::Sleeping => ("Container · Sleeping", UiTone::Muted, "cpu"),
        ComputeState::IsolateOnly => ("Isolate", UiTone::Muted, "zap"),
        ComputeState::None => ("Local", UiTone::Muted, "laptop"),
    }
}
