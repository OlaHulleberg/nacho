use std::collections::BTreeMap;

use nacho_contracts::projects::{
    GitChangedFile, GitDiffRes, GitStatusRes, LocalFileEntry, ProjectInfo,
};
use nacho_contracts::ui::{
    Axis, ButtonVariant, DiffLine, DiffLineKind, NodeStyle, TextSize, UiNode, UiSlot, UiSurface,
    UiTone,
};
use serde_json::{Value, json};

use crate::agents::{self, AgentsView};
use crate::api::PRIORITY;
use crate::host::{Host, HostError, encode};
use crate::lineage;
use crate::manifest::{ID, SERVICE};
use crate::nodes::{self, Action, ListEntry};
use crate::projects::{self, ProjectView};
use crate::state::{self, StudioState};

pub(crate) const SURFACE_ID: &str = "nacho.ui.workbench.right-drawer";

pub(crate) async fn render<H: Host>(host: &H) -> Result<Value, HostError> {
    let mut studio = state::load(host).await?;
    studio.changes_expanded = state::load_changes_expanded(host).await;
    let view = projects::load(host, studio.selected_session_id.as_deref()).await;
    let status = match &view.active {
        Some(project) => Some(projects::git_status(host, project).await),
        None => None,
    };
    let dirty = status.as_ref().map_or(0, |git| git.files.len());
    let agents_view = agents::load(host, &studio).await;
    let body = body(host, &studio, &view, status.as_ref(), &agents_view).await;
    let frame_children = vec![header(&studio, dirty, agents_view.active_count), body];
    encode(&UiSurface {
        id: SURFACE_ID.to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        slot: UiSlot::Named {
            name: "right_drawer".to_owned(),
        },
        priority: PRIORITY,
        root: nodes::frame(frame_children),
    })
}

fn header(studio: &StudioState, dirty: usize, active_agents: usize) -> UiNode {
    let changes_label = if dirty > 0 {
        format!("Changes {dirty}")
    } else {
        "Changes".to_owned()
    };
    let agents_label = if active_agents > 0 {
        format!("Agents {active_agents}")
    } else {
        "Agents".to_owned()
    };
    let left = nodes::row(
        4,
        vec![
            tab(studio, "changes", "git-branch", changes_label.as_str()),
            tab(studio, "files", "file-code", "Files"),
            tab(studio, "agents", "bot", agents_label.as_str()),
        ],
    );
    let close = Action::new("drawer-close", "service.ui.shell", "close_drawer")
        .icon("x")
        .tooltip("Close drawer")
        .variant(ButtonVariant::Icon)
        .build();
    nodes::boxed(nodes::header_style(), vec![left, close])
}

fn tab(studio: &StudioState, name: &str, icon: &str, label: &str) -> UiNode {
    let active = studio.drawer_is(name);
    Action::new(&format!("drawer-tab-{name}"), SERVICE, "set_drawer")
        .icon(icon)
        .label(label)
        .variant(if active {
            ButtonVariant::Secondary
        } else {
            ButtonVariant::Ghost
        })
        .payload(json!({ "drawer": name }))
        .build()
}

async fn body<H: Host>(
    host: &H,
    studio: &StudioState,
    view: &ProjectView,
    status: Option<&GitStatusRes>,
    agents_view: &AgentsView,
) -> UiNode {
    let mut children = if studio.drawer_is("files") {
        files_panel(host, studio, view).await
    } else if studio.drawer_is("agents") {
        agents::panel(agents_view, studio)
    } else {
        changes_panel(host, studio, view, status).await
    };
    if !studio.drawer_is("agents") {
        let lineage_view = lineage::load(host, studio).await;
        if lineage_view.has_any() {
            let prev_open = state::load_prev_agents_expanded(host).await;
            let show_all = state::load_prev_agents_all(host).await;
            children.push(UiNode::Divider);
            children.push(lineage::section(
                &lineage_view,
                studio.selected_session_id.is_some(),
                prev_open,
                show_all,
            ));
        }
    }
    UiNode::Scroll {
        id: "drawer-scroll".to_owned(),
        style: NodeStyle {
            axis: Axis::Vertical,
            padding_x: Some(12),
            padding_y: Some(10),
            gap: Some(6),
            ..NodeStyle::default()
        },
        children,
    }
}

async fn changes_panel<H: Host>(
    host: &H,
    studio: &StudioState,
    view: &ProjectView,
    cached_status: Option<&GitStatusRes>,
) -> Vec<UiNode> {
    let Some(project) = &view.active else {
        return vec![hint("No workspace selected.")];
    };
    let owned_status;
    let status = match cached_status {
        Some(existing) => existing,
        None => {
            owned_status = projects::git_status(host, project).await;
            &owned_status
        }
    };
    let mut children = vec![changes_toggle_header(studio, project, status)];
    let expanded = studio.changes_expanded || studio.selected_file.is_some();
    if status.files.is_empty() {
        if expanded {
            children.push(hint("Working tree clean."));
        }
        return children;
    }
    if expanded {
        children.extend(status.files.iter().map(|file| change_item(studio, file)));
        if let Some(path) = &studio.selected_file {
            children.push(diff_block(host, project, path).await);
        }
    }
    children
}

fn changes_toggle_header(
    studio: &StudioState,
    project: &ProjectInfo,
    status: &GitStatusRes,
) -> UiNode {
    let expanded = studio.changes_expanded || studio.selected_file.is_some();
    let chevron = if expanded { "chevron-down" } else { "chevron-right" };
    let branch_label = status
        .branch
        .as_deref()
        .map_or_else(|| project.name.clone(), |branch| format!("vs {branch}"));
    let left = nodes::row(
        6,
        vec![
            nodes::icon(chevron, 12, UiTone::Muted),
            nodes::bold("Changes", TextSize::Xs, UiTone::Default),
            nodes::mono(branch_label, TextSize::Xs, UiTone::Muted),
        ],
    );
    let right = nodes::row(
        4,
        vec![
            nodes::badge(format!("+{}", status.total_additions), UiTone::Success),
            nodes::badge(format!("-{}", status.total_deletions), UiTone::Danger),
        ],
    );
    UiNode::Clickable {
        id: "changes-collapse-toggle".to_owned(),
        style: NodeStyle {
            axis: Axis::Horizontal,
            align: Some(nacho_contracts::ui::Align::Center),
            justify: Some(nacho_contracts::ui::Justify::Between),
            padding_x: Some(8),
            padding_y: Some(6),
            radius: Some(7),
            gap: Some(6),
            ..NodeStyle::default()
        },
        active: false,
        service: SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "toggle_changes".to_owned(),
        payload: json!({}),
        children: vec![left, right],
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

async fn diff_block<H: Host>(host: &H, project: &ProjectInfo, path: &str) -> UiNode {
    let diff = projects::git_diff(host, project, path).await;
    diff_node(&diff)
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

async fn files_panel<H: Host>(
    host: &H,
    studio: &StudioState,
    view: &ProjectView,
) -> Vec<UiNode> {
    if let Some(project) = &view.active {
        let entries = projects::list_files(host, project).await;
        if !entries.is_empty() {
            return project_files(host, studio, project, &entries).await;
        }
    }
    snapshot_files(host, studio).await
}

async fn project_files<H: Host>(
    host: &H,
    studio: &StudioState,
    project: &ProjectInfo,
    entries: &[LocalFileEntry],
) -> Vec<UiNode> {
    let files: Vec<&LocalFileEntry> = entries.iter().filter(|entry| !entry.is_dir).collect();
    let mut children = vec![nodes::text(
        format!("{} · {} files", project.name, files.len()),
        TextSize::Xs,
        UiTone::Muted,
    )];
    children.extend(files.iter().map(|entry| local_item(studio, entry)));
    if let Some(path) = &studio.selected_file {
        let content = projects::read_file(host, project, path).await;
        children.push(file_content(
            path,
            content.as_deref().unwrap_or("Unable to read file."),
        ));
    }
    children
}

fn local_item(studio: &StudioState, entry: &LocalFileEntry) -> UiNode {
    let selected = studio.selected_file.as_deref() == Some(entry.path.as_str());
    let size = format!("{}B", entry.size_bytes);
    ListEntry::new(&format!("file-{}", entry.path), &entry.path)
        .icon("file-code")
        .trailing(Some(size.as_str()))
        .active(selected)
        .action(SERVICE, "select_file")
        .payload(json!({ "path": &entry.path }))
        .build()
}

async fn snapshot_files<H: Host>(host: &H, studio: &StudioState) -> Vec<UiNode> {
    let files = projects::snapshot(host, studio.selected_session_id.as_deref()).await;
    snapshot_rows(studio, &files)
}

fn snapshot_rows(studio: &StudioState, files: &BTreeMap<String, String>) -> Vec<UiNode> {
    if files.is_empty() {
        return vec![hint("No files in this thread yet.")];
    }
    let mut children = vec![nodes::text(
        format!("{} cloud files", files.len()),
        TextSize::Xs,
        UiTone::Muted,
    )];
    for (path, content) in files {
        let selected = studio.selected_file.as_deref() == Some(path.as_str());
        let size = format!("{}B", content.len());
        children.push(
            ListEntry::new(&format!("file-{path}"), path)
                .icon("file-code")
                .trailing(Some(size.as_str()))
                .active(selected)
                .action(SERVICE, "select_file")
                .payload(json!({ "path": path }))
                .build(),
        );
    }
    if let Some(path) = &studio.selected_file
        && let Some(content) = files.get(path)
    {
        children.push(file_content(path, content));
    }
    children
}

fn file_content(path: &str, content: &str) -> UiNode {
    let lines: Vec<DiffLine> = content
        .lines()
        .enumerate()
        .map(|(index, text)| DiffLine {
            kind: DiffLineKind::Context,
            line_no: Some(index as u32 + 1),
            text: text.to_owned(),
        })
        .collect();
    UiNode::DiffView {
        path: path.to_owned(),
        additions: lines.len() as u32,
        deletions: 0,
        lines,
    }
}

fn hint(message: &str) -> UiNode {
    nodes::text(message, TextSize::Sm, UiTone::Muted)
}