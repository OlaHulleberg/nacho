use nacho_contracts::projects::{GitChangedFile, GitDiffRes, GitStatusRes, ProjectInfo};
use nacho_contracts::ui::{Align, Axis, Justify, NodeStyle, TextSize, UiNode, UiTone};
use serde_json::json;

use super::{DrawerContext, hint};
use crate::compute;
use crate::host::Host;
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, ListEntry};
use crate::projects;
use crate::state::StudioState;

pub(super) async fn panel<H: Host>(
    host: &H,
    studio: &StudioState,
    ctx: &DrawerContext,
) -> Vec<UiNode> {
    let Some(project) = &ctx.view.active else {
        return vec![hint("No workspace selected.")];
    };
    let Some(status) = &ctx.status else {
        return vec![hint("No changes available.")];
    };
    let expanded = studio.changes_expanded || studio.selected_file.is_some();
    let mut children = vec![changes_toggle_header(project, status, expanded)];
    if status.files.is_empty() {
        if expanded {
            children.push(hint("Working tree clean."));
        }
        return children;
    }
    if expanded {
        children.extend(status.files.iter().map(|file| change_item(studio, file)));
        if let Some(path) = &studio.selected_file {
            let diff = if ctx.use_remote_diff
                && let Some(sid) = studio.selected_session_id.as_deref()
            {
                compute::remote_git_diff(host, sid, path).await
            } else {
                projects::git_diff(host, project, path).await
            };
            children.push(diff_node(&diff));
        }
    }
    children
}

fn totals(status: &GitStatusRes, expanded: bool) -> UiNode {
    let chevron = if expanded {
        "chevron-down"
    } else {
        "chevron-right"
    };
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

fn changes_toggle_header(project: &ProjectInfo, status: &GitStatusRes, expanded: bool) -> UiNode {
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
        payload: json!({}),
        children,
        context_menu: Vec::new(),
    }
}

fn change_item(studio: &StudioState, file: &GitChangedFile) -> UiNode {
    let selected = studio.selected_file.as_deref() == Some(file.path.as_str());
    let metric = format!("+{} -{}", file.additions, file.deletions);
    ListEntry::new(&format!("change-{}", file.path), &file.path)
        .icon("file-code")
        .badge(Some(file.status.as_str()))
        .trailing(Some(metric.as_str()))
        .active(selected)
        .action(SERVICE, "select_file")
        .payload(json!({ "path": &file.path }))
        .build()
}

fn diff_node(diff: &GitDiffRes) -> UiNode {
    if diff.lines.is_empty() {
        return UiNode::Card {
            title: Some("No diff available".to_owned()),
            tone: UiTone::Muted,
            children: vec![nodes::text(
                "This file has no tracked changes.",
                TextSize::Xs,
                UiTone::Muted,
            )],
        };
    }
    UiNode::DiffView {
        path: diff.path.clone(),
        additions: diff.additions,
        deletions: diff.deletions,
        lines: diff.lines.clone(),
    }
}
