use super::*;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Health {
    NoSource,
    Disabled,
    Syncing,
    Failed,
    Unchecked,
    Verified,
}

pub(super) fn health(state: &ReposState) -> Health {
    let enabled = || state.sources.iter().filter(|s| s.enabled);
    if state.sources.is_empty() {
        Health::NoSource
    } else if enabled().next().is_none() {
        Health::Disabled
    } else if enabled().any(|s| state.syncing.contains(&s.id)) {
        Health::Syncing
    } else if enabled().any(|s| s.last_error.is_some()) {
        Health::Failed
    } else if enabled().any(|s| s.last_synced_at.is_none()) {
        Health::Unchecked
    } else {
        Health::Verified
    }
}

pub(super) fn button(state: &ReposState, source: Option<&RepoSourceView>) -> UiNode {
    let id = source.map_or_else(
        || "repos-refresh-all".into(),
        |s| format!("repo-sync-{}", s.id),
    );
    let action = match &state.action_plugin {
        Some(owner) => Action::new(&id, services::PLUGIN_REPOS, "refresh_repos").plugin_id(owner),
        None => Action::new(&id, SERVICE, "refresh_plugin_repos"),
    };
    action
        .label("Sync")
        .icon("refresh-cw")
        .disabled(!state.syncing.is_empty() || source.is_some_and(|s| !s.enabled))
        .loading(source.map_or(!state.syncing.is_empty(), |s| state.syncing.contains(&s.id)))
        .payload(json!({"repo_id":source.map(|s| &s.id)}))
        .build()
}

fn description(health: &Health, cached: bool) -> (&'static str, &'static str, UiTone) {
    match health {
        Health::NoSource => (
            "globe",
            "Add a repository to browse plugins.",
            UiTone::Muted,
        ),
        Health::Disabled => (
            "globe",
            "Enable a repository to check for plugins.",
            UiTone::Muted,
        ),
        Health::Syncing => ("refresh-cw", "Syncing repositories…", UiTone::Default),
        Health::Failed if cached => (
            "triangle-alert",
            "Sync failed · Showing the last verified catalog",
            UiTone::Warning,
        ),
        Health::Failed => (
            "triangle-alert",
            "Sync failed · Check your connection or sign in under Repositories.",
            UiTone::Warning,
        ),
        Health::Unchecked if cached => (
            "refresh-cw",
            "Some repositories have never synced.",
            UiTone::Muted,
        ),
        Health::Unchecked => (
            "refresh-cw",
            "Never synced · Sync to load the catalog and check for updates.",
            UiTone::Muted,
        ),
        Health::Verified if !cached => (
            "shield-check",
            "Verified · No plugins in the catalog",
            UiTone::Muted,
        ),
        Health::Verified => ("shield-check", "Verified catalog", UiTone::Success),
    }
}

pub(super) fn status(state: &ReposState) -> UiNode {
    let health = health(state);
    let cached = !state.catalog.is_empty();
    let (icon, text, tone) = description(&health, cached);
    let label = if cached {
        let installed = state
            .catalog
            .iter()
            .filter(|item| item.installed_version.is_some())
            .count();
        format!(
            "{text} · {} listed · {installed} already installed",
            state.catalog.len()
        )
    } else {
        text.to_owned()
    };
    let action = match health {
        Health::NoSource | Health::Disabled => {
            Action::new("manage-sources", SERVICE, "set_plugin_tab")
                .label("Repositories")
                .payload(json!({"tab":"repos"}))
                .build()
        }
        _ => button(state, None),
    };
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(8),
            ..Default::default()
        },
        vec![
            nodes::icon(icon, 16, tone),
            nodes::boxed(
                NodeStyle {
                    flex_grow: Some(1),
                    ..Default::default()
                },
                vec![nodes::text(label, TextSize::Sm, UiTone::Default)],
            ),
            action,
        ],
    )
}
