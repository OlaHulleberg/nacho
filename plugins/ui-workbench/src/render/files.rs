use std::collections::BTreeMap;

use nacho_contracts::projects::{GitChangedFile, GitStatusRes};
use nacho_contracts::ui::{TextSize, UiNode, UiTone};
use serde_json::json;

use super::{DrawerContext, hint};
use crate::host::Host;
use crate::manifest::SERVICE;
use crate::nodes::{self, ListEntry};
use crate::projects;
use crate::state::StudioState;

pub(super) async fn panel<H: Host>(
    host: &H,
    studio: &StudioState,
    ctx: &DrawerContext,
) -> Vec<UiNode> {
    if let Some(project) = &ctx.view.active {
        let entries = projects::list_files(host, project).await;
        let sizes = entries
            .iter()
            .filter(|entry| !entry.is_dir)
            .map(|entry| (entry.path.as_str(), entry.size_bytes));
        let mut children = rows(studio, &project.name, sizes, ctx.local_status.as_ref());
        if !children.is_empty() {
            if let Some(path) = &studio.selected_file {
                let content = projects::read_file(host, project, path).await;
                children.extend(preview(path, content));
            }
            return children;
        }
    }
    let mut files = projects::snapshot(host, studio.selected_session_id.as_deref()).await;
    if files.is_empty() {
        return if ctx.view.active.is_none() {
            vec![hint(
                "No workspace selected. Choose a workspace in chat to browse its files.",
            )]
        } else {
            vec![hint("No files available in this workspace.")]
        };
    }
    let sizes = files
        .iter()
        .map(|(path, text)| (path.as_str(), text.len() as u64));
    let mut children = rows(studio, "Thread snapshot", sizes, ctx.remote_status.as_ref());
    if let Some(path) = &studio.selected_file {
        children.extend(preview(path, files.remove(path)));
    }
    children
}

fn rows<'a>(
    studio: &StudioState,
    title: &str,
    files: impl Iterator<Item = (&'a str, u64)>,
    status: Option<&GitStatusRes>,
) -> Vec<UiNode> {
    let changes: BTreeMap<_, _> = status
        .into_iter()
        .flat_map(|git| &git.files)
        .map(|file| (file.path.as_str(), file))
        .collect();
    let mut children = Vec::new();
    for (path, size) in files {
        let entry = item(studio, "file", path);
        let entry = match changes.get(path) {
            Some(file) => with_status(entry, file),
            None => entry.trailing(Some(&format!("{size} B"))),
        };
        children.push(entry.build());
    }
    let count = children.len();
    if count == 0 {
        return children;
    }
    let noun = if count == 1 { "file" } else { "files" };
    children.insert(
        0,
        nodes::text(
            format!("{title} · {count} {noun}"),
            TextSize::Xs,
            UiTone::Muted,
        ),
    );
    children
}

pub(super) fn item(studio: &StudioState, prefix: &str, path: &str) -> ListEntry {
    ListEntry::new(&format!("{prefix}-{path}"), path)
        .icon("file-code")
        .active(studio.selected_file.as_deref() == Some(path))
        .action(SERVICE, "select_file")
        .payload(json!({ "path": path, "session_id": studio.selected_session_id }))
}

pub(super) fn untracked(file: &GitChangedFile) -> bool {
    matches!(file.status.trim(), "??" | "?") || file.status.eq_ignore_ascii_case("untracked")
}

pub(super) fn with_status(entry: ListEntry, file: &GitChangedFile) -> ListEntry {
    if untracked(file) {
        return entry.badge(Some("Untracked"));
    }
    let entry = entry.badge(Some(file.status.trim()));
    if file.additions == 0 && file.deletions == 0 {
        return entry;
    }
    entry.trailing(Some(&format!("+{} -{}", file.additions, file.deletions)))
}

pub(super) fn preview(path: &str, content: Option<String>) -> Vec<UiNode> {
    let body = match content {
        Some(value) if value.is_empty() => hint("This file is empty."),
        Some(value) => UiNode::Code {
            value,
            language: None,
        },
        None => hint("File preview unavailable."),
    };
    vec![
        nodes::bold(
            format!("File preview · {path}"),
            TextSize::Sm,
            UiTone::Default,
        ),
        body,
    ]
}
