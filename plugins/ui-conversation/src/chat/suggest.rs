use nacho_contracts::commands::ListCommandsRes;
use nacho_contracts::projects::LocalFsListRes;
use nacho_contracts::services;
use nacho_contracts::ui::{SuggestGroup, Suggestion};
use serde_json::json;

use crate::host::{Host, call_json};

pub(super) fn build_groups(
    commands: Vec<Suggestion>,
    files: Vec<Suggestion>,
) -> Vec<SuggestGroup> {
    [('/', commands), ('@', files)]
        .into_iter()
        .filter(|(_, items)| !items.is_empty())
        .map(|(trigger, items)| SuggestGroup { trigger, items })
        .collect()
}

pub(super) async fn commands<H: Host>(host: &H) -> Vec<Suggestion> {
    let Ok(listed) =
        call_json::<_, _, ListCommandsRes>(host, services::COMMANDS, "list", &json!({})).await
    else {
        return Vec::new();
    };
    listed
        .commands
        .into_iter()
        .map(|command| Suggestion {
            insert: format!("/{} ", command.name),
            detail: Some(command.description).filter(|text| !text.is_empty()),
            label: command.name,
        })
        .collect()
}

pub(super) async fn workspace_files<H: Host>(
    host: &H,
    session_id: Option<&str>,
    project_id: &str,
) -> Vec<Suggestion> {
    if project_id.trim().is_empty() {
        return Vec::new();
    }
    let request = match session_id {
        Some(sid) => json!({ "session_id": sid, "project_id": project_id }),
        None => json!({ "project_id": project_id }),
    };
    let Ok(files) =
        call_json::<_, _, LocalFsListRes>(host, services::PROJECTS, "list_files", &request).await
    else {
        return Vec::new();
    };
    files
        .entries
        .into_iter()
        .filter(|entry| !entry.is_dir && !entry.path.trim().is_empty())
        .take(100)
        .map(|entry| Suggestion {
            insert: format!("@{} ", entry.path),
            label: entry.path,
            detail: None,
        })
        .collect()
}

pub(super) fn placeholder(running: bool, touch: bool, groups: &[SuggestGroup]) -> &'static str {
    if running {
        if touch {
            return "Steer, or hold send for options…";
        }
        return "Enter steers · Tab queues…";
    }
    let has = |trigger| {
        groups
            .iter()
            .any(|group| group.trigger == trigger && !group.items.is_empty())
    };
    match (has('/'), has('@')) {
        (true, true) => "Ask anything, @ for files, / for commands",
        (true, false) => "Ask anything, / for commands",
        (false, true) => "Ask anything, @ for files",
        (false, false) => "Ask anything…",
    }
}
