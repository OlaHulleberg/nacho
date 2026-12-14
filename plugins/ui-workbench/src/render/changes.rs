use nacho_contracts::projects::{GitChangedFile, GitStatusRes, ProjectInfo};
use nacho_contracts::ui::{Align, Axis, Justify, NodeStyle, TextSize, UiNode, UiTone};
use serde_json::json;

use super::{DrawerContext, files, hint};
use crate::compute;
use crate::host::Host;
use crate::manifest::{ID, SERVICE};
use crate::nodes;
use crate::projects;
use crate::state::StudioState;

pub(super) async fn panel<H: Host>(
    host: &H,
    studio: &StudioState,
    ctx: &DrawerContext,
) -> Vec<UiNode> {
    let Some(project) = &ctx.view.active else {
        return vec![hint(
            "No workspace selected. Choose a workspace in chat to review changes.",
        )];
    };
    let Some(status) = ctx.status() else {
        let message = if ctx.git_loading {
            "Loading workspace changes..."
        } else {
            "Unable to load workspace changes."
        };
        return vec![hint(message)];
    };
    if !status.is_repo && status.files.is_empty() {
        return vec![hint("This workspace is not a Git repository.")];
    }
    let selected = status
        .files
        .iter()
        .find(|file| studio.selected_file.as_ref() == Some(&file.path));
    let expanded = studio.changes_expanded || studio.selected_file.is_some();
    let mut children = vec![changes_toggle_header(project, status, expanded, studio)];
    if !expanded {
        return children;
    }
    if status.files.is_empty() {
        children.push(hint("Working tree clean."));
    }
    for file in &status.files {
        let entry = files::item(studio, "change", &file.path);
        children.push(files::with_status(entry, file).build());
    }
    if let Some(file) = selected {
        let remote = ctx
            .remote_status
            .as_ref()
            .and(studio.selected_session_id.as_deref());
        children.extend(review(host, project, remote, file).await);
    }
    children
}

async fn review<H: Host>(
    host: &H,
    project: &ProjectInfo,
    remote: Option<&str>,
    file: &GitChangedFile,
) -> Vec<UiNode> {
    let path = &file.path;
    if files::untracked(file) {
        let content = match remote {
            Some(sid) => projects::snapshot(host, Some(sid)).await.remove(path),
            None => projects::read_file(host, project, path).await,
        };
        return files::preview(path, content);
    }
    if file.additions == 0 && file.deletions == 0 {
        return vec![hint("No line changes reported for this file.")];
    }
    let diff = match remote {
        Some(sid) => compute::remote_git_diff(host, sid, path).await,
        None => projects::git_diff(host, project, path).await,
    };
    if diff.lines.is_empty() {
        return vec![hint("Patch unavailable.")];
    }
    vec![
        nodes::bold("Unified diff", TextSize::Sm, UiTone::Default),
        UiNode::DiffView {
            path: path.clone(),
            additions: file.additions,
            deletions: file.deletions,
            lines: diff.lines,
        },
    ]
}

fn totals(status: &GitStatusRes, expanded: bool) -> UiNode {
    let chevron = if expanded {
        "chevron-down"
    } else {
        "chevron-right"
    };
    if status.total_additions == 0 && status.total_deletions == 0 {
        return nodes::icon(chevron, 13, UiTone::Muted);
    }
    nodes::row(
        6,
        vec![
            nodes::mono(
                format!("+{}", status.total_additions),
                TextSize::Sm,
                UiTone::Success,
            ),
            nodes::mono(
                format!("-{}", status.total_deletions),
                TextSize::Sm,
                UiTone::Danger,
            ),
            nodes::icon(chevron, 13, UiTone::Muted),
        ],
    )
}

fn changes_toggle_header(
    project: &ProjectInfo,
    status: &GitStatusRes,
    expanded: bool,
    studio: &StudioState,
) -> UiNode {
    let title = nodes::row(
        7,
        vec![
            nodes::icon("folder", 15, UiTone::Accent),
            nodes::bold(&project.name, TextSize::Sm, UiTone::Default),
        ],
    );
    let mut children = vec![nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Between),
            gap: Some(8),
            ..NodeStyle::default()
        },
        vec![title, totals(status, expanded)],
    )];
    if let Some(branch) = status.branch.as_deref().or(project.git_branch.as_deref()) {
        children.push(nodes::row(
            7,
            vec![
                nodes::icon("git-branch", 15, UiTone::Muted),
                nodes::mono(branch, TextSize::Xs, UiTone::Muted),
            ],
        ));
    }
    UiNode::Clickable {
        id: "changes-collapse-toggle".to_owned(),
        style: NodeStyle {
            padding_x: Some(8),
            padding_y: Some(7),
            radius: Some(8),
            gap: Some(5),
            ..NodeStyle::default()
        },
        active: false,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "toggle_changes".to_owned(),
        payload: json!({"session_id":studio.selected_session_id}),
        children,
        context_menu: Vec::new(),
    }
}
