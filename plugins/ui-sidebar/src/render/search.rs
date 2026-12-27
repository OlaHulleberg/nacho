use super::*;

const PAGE: usize = 5;

pub(crate) enum Match<'a> {
    Thread(&'a SessionMeta, Option<&'a str>),
    Workspace(&'a nacho_contracts::projects::ProjectInfo),
}

pub(crate) fn inline_hit<'a>(
    sessions: &'a [SessionMeta],
    projects: &'a ProjectView,
    query: &str,
    ui: &SidebarUiState,
    drawer: bool,
) -> Vec<Match<'a>> {
    let (pinned, threads) =
        super::pins::active_threads(sessions, projects, &query.trim().to_lowercase(), ui);
    if let Some(session) = pinned.into_iter().chain(threads).next() {
        vec![Match::Thread(session, None)]
    } else if drawer && !query.trim().is_empty() {
        index(sessions, projects, query)
            .into_iter()
            .take(1)
            .collect()
    } else {
        Vec::new()
    }
}

pub(crate) fn index<'a>(
    sessions: &'a [SessionMeta],
    projects: &'a ProjectView,
    query: &str,
) -> Vec<Match<'a>> {
    let query = query.trim().to_lowercase();
    let mut hits: Vec<_> = sessions
        .iter()
        .filter_map(|s| {
            let name = projects.project_name_for(&s.id);
            (!s.is_subagent() && matches_thread(s, name, &query)).then_some(Match::Thread(s, name))
        })
        .collect();
    hits.extend(
        projects
            .projects
            .iter()
            .filter(|p| p.name.to_lowercase().contains(&query))
            .map(Match::Workspace),
    );
    hits
}

pub(super) fn age(now: u64, session: &SessionMeta) -> Option<String> {
    let timestamp = session.sort_timestamp_ms();
    if timestamp == 0 || now == 0 {
        return None;
    }
    let minutes = now.saturating_sub(timestamp) / 60_000;
    Some(match minutes {
        0 => "now".into(),
        1..60 => format!("{minutes}m ago"),
        60..1440 => format!("{}h ago", minutes / 60),
        _ => format!("{}d ago", minutes / 1440),
    })
}

impl Match<'_> {
    pub(super) fn row(&self, active: bool, now: u64) -> UiNode {
        let (id, title, icon, subtitle, action, payload) = match self {
            Self::Thread(s, name) => {
                let mut detail = name.unwrap_or("No workspace").to_owned();
                if let Some(time) = age(now, s) {
                    detail.push_str(&format!(" · {time}"));
                }
                if s.archived {
                    detail.push_str(" · Archived");
                }
                (
                    format!("result-thread-{}", s.id),
                    &s.title,
                    "message-square",
                    detail,
                    "pick_thread",
                    json!({"session_id":s.id}),
                )
            }
            Self::Workspace(p) => (
                format!("result-workspace-{}", p.id),
                &p.name,
                crate::projects::workspace_icon(p),
                format!("{} · New thread", crate::projects::workspace_detail(p)),
                "new_thread",
                json!({"project_id":p.id}),
            ),
        };
        UiNode::ListItem {
            id,
            title: title.clone(),
            icon: Some(icon.into()),
            subtitle: Some(subtitle),
            trailing: None,
            badge: None,
            active,
            service: SERVICE.into(),
            plugin_id: ID.into(),
            action_id: action.into(),
            payload,
        }
    }
}

pub(super) fn results(
    studio: &StudioState,
    ui: &SidebarUiState,
    sessions: &[SessionMeta],
    projects: &ProjectView,
) -> Vec<UiNode> {
    let hits = index(sessions, projects, &studio.search_query);
    let mut children = vec![navigation::search_field(
        studio,
        ui,
        navigation::SearchField::Modal,
    )];
    if hits.is_empty() {
        children.extend(empty_threads(&studio.search_query));
        if !studio.search_query.is_empty() {
            children.push(navigation::clear_button());
        }
        return children;
    }
    let cursor = ui.search_cursor.min(hits.len() - 1);
    let start = cursor / PAGE * PAGE;
    let now = crate::host::now_ms();
    let rows = hits
        .iter()
        .enumerate()
        .skip(start)
        .take(PAGE)
        .map(|(i, hit)| hit.row(i == cursor, now))
        .collect();
    children.push(nodes::boxed(
        NodeStyle {
            gap: Some(4),
            ..Default::default()
        },
        rows,
    ));
    if hits.len() > PAGE {
        children.push(pager(start, hits.len()));
    }
    children
}

fn pager(start: usize, count: usize) -> UiNode {
    let mut items = vec![
        nodes::label(
            format!("{}–{} of {count}", start + 1, (start + PAGE).min(count)),
            TextSize::Xs,
            UiTone::Muted,
            false,
        ),
        UiNode::Spacer,
    ];
    for (offset, label, icon) in [
        (start.checked_sub(PAGE), "Previous results", "chevron-left"),
        (
            (start + PAGE < count).then_some(start + PAGE),
            "Next results",
            "chevron-right",
        ),
    ] {
        if let Some(index) = offset {
            items.push(
                Action::new(&format!("search-{icon}"), SERVICE, "search_page")
                    .icon(icon)
                    .tooltip(label)
                    .variant(ButtonVariant::Icon)
                    .payload(json!({"index":index}))
                    .build(),
            );
        }
    }
    nodes::boxed(nodes::bar_style(32), items)
}
