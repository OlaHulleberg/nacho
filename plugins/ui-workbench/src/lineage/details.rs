use nacho_contracts::orchestration::{TaskRole, TaskView, WorkState, WorkspaceIsolation};
use nacho_contracts::ui::{HoverCard, HoverCardRow, HoverCardSection, HoverCardStatus, UiTone};

use super::{LineageEntry, started_at, truncate_title};
use crate::agents::{AgentIcons, role_label, target_label};

const PREVIEW_CHARS: usize = 280;

pub(super) fn hover_card(entry: &LineageEntry, icons: &AgentIcons, running: bool) -> HoverCard {
    let task = entry.task.as_ref();
    HoverCard {
        title: entry.session.title.split_whitespace().collect::<Vec<_>>().join(" "),
        status: Some(status(entry, running)),
        rows: rows(task, icons.target_for(&entry.session.id)),
        sections: task.map(|task| sections(task, running)).unwrap_or_default(),
        footer: Some(footer(entry)),
    }
}

fn status(entry: &LineageEntry, running: bool) -> HoverCardStatus {
    let state = entry.task.as_ref().map(|task| task.work_state);
    let (label, tone) = match (running, state) {
        (true, Some(WorkState::WaitingForChildren)) => ("Waiting for subagents", UiTone::Warning),
        (true, _) => ("Running", UiTone::Accent),
        (false, Some(WorkState::ResultAvailable)) => ("Done", UiTone::Success),
        (false, Some(WorkState::Failed)) => ("Failed", UiTone::Danger),
        (false, Some(WorkState::Cancelled)) => ("Cancelled", UiTone::Muted),
        (false, _) => ("Idle", UiTone::Muted),
    };
    HoverCardStatus {
        label: match entry.duration_ms.filter(|_| !running) {
            Some(ms) => format!("{label} · {}", format_duration(ms)),
            None => label.to_owned(),
        },
        tone,
        started_at_ms: started_at(&entry.session, entry.task.as_ref()).filter(|_| running),
    }
}

fn format_duration(ms: u64) -> String {
    let seconds = ms / 1000;
    match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, seconds) => format!("{seconds}s"),
        (0, minutes, seconds) => format!("{minutes}m {seconds}s"),
        (hours, minutes, _) => format!("{hours}h {minutes}m"),
    }
}

fn rows(task: Option<&TaskView>, target: Option<&str>) -> Vec<HoverCardRow> {
    let context = task.map(|task| &task.context);
    let model = target.map(str::to_owned).or_else(|| {
        let task = task?;
        target_label(None, task.provider_id.as_deref(), task.model.as_deref())
    });
    let fields = [
        ("Model", model, false),
        (
            "Reasoning",
            task.and_then(|task| task.reasoning_effort)
                .map(|effort| effort.as_str().to_owned()),
            false,
        ),
        (
            "Role",
            context
                .and_then(|context| context.role)
                .filter(|role| *role != TaskRole::General)
                .map(|role| role_label(role).to_owned()),
            false,
        ),
        ("Isolation", task.and_then(isolation), false),
        (
            "Branch",
            context.and_then(|context| context.worktree_branch.clone()),
            true,
        ),
        (
            "Worktree",
            context
                .and_then(|context| context.worktree_path.as_deref())
                .map(short_path),
            true,
        ),
        (
            "Permissions",
            context
                .and_then(|context| context.permission_mode)
                .map(|mode| mode.as_str().replace('_', " ")),
            false,
        ),
    ];
    fields
        .into_iter()
        .filter_map(|(label, value, mono)| {
            let value = value.filter(|value| !value.trim().is_empty())?;
            Some(HoverCardRow {
                label: label.to_owned(),
                value,
                mono,
            })
        })
        .collect()
}

fn isolation(task: &TaskView) -> Option<String> {
    let mode = task.context.isolation.map(|isolation| match isolation {
        WorkspaceIsolation::Shared => "shared",
        WorkspaceIsolation::Worktree => "worktree",
        WorkspaceIsolation::Sandbox => "sandbox",
    });
    let runtime = task.context.runtime_id.as_deref().map(str::trim);
    let parts: Vec<_> = [mode, runtime]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn short_path(path: &str) -> String {
    let parts: Vec<_> = path
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    match parts.as_slice() {
        [_, .., parent, name] => format!("…/{parent}/{name}"),
        _ => path.to_owned(),
    }
}

fn sections(task: &TaskView, running: bool) -> Vec<HoverCardSection> {
    let outcome = match (task.error.as_deref(), task.summary.as_deref()) {
        _ if running => None,
        (Some(error), _) if task.work_state == WorkState::Cancelled => {
            Some(("Reason", error, UiTone::Muted))
        }
        (Some(error), _) => Some(("Error", error, UiTone::Danger)),
        (None, summary) => summary.map(|text| ("Result", text, UiTone::Default)),
    };
    task.context
        .task
        .as_deref()
        .map(|text| ("Task", text, UiTone::Default))
        .into_iter()
        .chain(outcome)
        .filter_map(|(label, text, tone)| {
            let text = truncate_title(text, PREVIEW_CHARS);
            (!text.is_empty()).then(|| HoverCardSection {
                label: label.to_owned(),
                text,
                tone,
            })
        })
        .collect()
}

fn footer(entry: &LineageEntry) -> String {
    match entry.task.as_ref().map(|task| task.task_id.as_str()) {
        Some(task_id) if !task_id.is_empty() => format!("{task_id} · {}", entry.session.id),
        _ => entry.session.id.clone(),
    }
}
