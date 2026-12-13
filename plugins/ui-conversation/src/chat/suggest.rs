use nacho_contracts::commands::ListCommandsRes;
use nacho_contracts::projects::LocalFsListRes;
use nacho_contracts::services;
use nacho_contracts::ui::{SuggestGroup, Suggestion};
use serde_json::json;

use crate::host::{Host, call_json, join2};
use crate::state;

pub(super) async fn command_suggestions<H: Host>(host: &H) -> Vec<SuggestGroup> {
    let (commands, files) = join2(commands(host), workspace_files(host)).await;
    [('/', commands), ('@', files)]
        .into_iter()
        .filter(|(_, items)| !items.is_empty())
        .map(|(trigger, items)| SuggestGroup { trigger, items })
        .collect()
}

async fn commands<H: Host>(host: &H) -> Vec<Suggestion> {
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

async fn workspace_files<H: Host>(host: &H) -> Vec<Suggestion> {
    let Ok(studio) = state::load(host).await else {
        return Vec::new();
    };
    let request = json!({ "session_id": studio.selected_session_id });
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

pub(super) fn placeholder(running: bool, groups: &[SuggestGroup]) -> &'static str {
    if running {
        return "Steer or queue a follow-up…";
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
