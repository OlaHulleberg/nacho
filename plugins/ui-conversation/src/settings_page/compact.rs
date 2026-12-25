use super::*;

pub(super) fn page(tab: &str, children: Vec<UiNode>) -> UiNode {
    let back = if tab == INDEX {
        let arrow = Action::new("settings-back", "service.ui.shell", "back")
            .icon("arrow-left")
            .tooltip("Back")
            .variant(ButtonVariant::Icon)
            .build();
        vec![
            arrow,
            nodes::bold("Settings", TextSize::Base, UiTone::Default),
        ]
    } else {
        let link = Action::new("settings-back", "service.ui.shell", "set_view")
            .icon("arrow-left")
            .label("Settings")
            .tooltip("Back to Settings")
            .variant(ButtonVariant::Ghost)
            .payload(json!({"view": "settings", "tab": INDEX}))
            .build();
        vec![link]
    };
    let bar = nodes::header::bar(nodes::header::identity(None, back), Vec::new());
    nodes::stage(vec![bar, scroll(tab, 14, children)])
}

pub(super) fn index(view: &NavView<'_>) -> Vec<UiNode> {
    sections(view.extras, view.mobile)
        .chunk_by(|a, b| group_name(a.3) == group_name(b.3))
        .map(|entries| group(view, entries))
        .collect()
}

fn group_name(order: i32) -> &'static str {
    match order {
        ..40 => "Connections",
        40..60 => "Preferences",
        _ => "System",
    }
}

fn group(view: &NavView<'_>, entries: &[Section<'_>]) -> UiNode {
    let title = nodes::bold(group_name(entries[0].3), TextSize::Sm, UiTone::Muted);
    let mut rows = Vec::new();
    for &(id, label, icon, _) in entries {
        if !rows.is_empty() {
            rows.push(UiNode::Divider);
        }
        rows.push(row(id, label, icon, hint(view, id)));
    }
    UiNode::Column {
        gap: 8,
        children: vec![title, nodes::boxed(settings_group_style(), rows)],
    }
}

fn hint(view: &NavView<'_>, id: &str) -> Option<String> {
    match id {
        "runtimes" => Some(
            view.runtimes
                .runtimes
                .iter()
                .find(|target| target.id == view.runtimes.default_runtime_id)
                .map_or_else(
                    || "Where new threads run".into(),
                    |target| format!("Default: {}", target.label),
                ),
        ),
        "accounts" => Some("Manage shared sign-ins".into()),
        "devices" => Some("Pair a phone or revoke access".into()),
        "workspaces" if view.mobile => Some(match view.projects.projects.len() {
            0 => "No workspaces available".into(),
            1 => "1 workspace".into(),
            count => format!("{count} workspaces"),
        }),
        "workspaces" => Some(match view.projects.projects.len() {
            0 => "Add a local folder".into(),
            1 => "1 local folder".into(),
            count => format!("{count} local folders"),
        }),
        "attachments" => Some(format!(
            "Keep assistant files for {} days",
            attachments::retention_days(view.studio)
        )),
        "appearance" => {
            let artwork = if crate::art::enabled(view.studio) {
                "on"
            } else {
                "off"
            };
            builtin_nav_badge(id, view).map(|theme| format!("{theme} theme · Artwork {artwork}"))
        }
        "permissions" => Some("Tool access and recovery".into()),
        _ => None,
    }
}

fn row(id: &str, label: &str, icon: &str, hint: Option<String>) -> UiNode {
    let mut copy = vec![nodes::header::title(label)];
    if let Some(hint) = hint {
        let mut subtitle = nodes::text(hint, TextSize::Xs, UiTone::Muted);
        if let UiNode::RichText { truncate, .. } = &mut subtitle {
            *truncate = true;
        }
        copy.push(subtitle);
    }
    let text = nodes::boxed(
        NodeStyle {
            flex_grow: Some(1),
            gap: Some(2),
            ..Default::default()
        },
        copy,
    );
    UiNode::Clickable {
        id: format!("settings-tab-{id}"),
        active: false,
        style: NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            height: Some(58),
            padding_x: Some(14),
            gap: Some(12),
            radius: Some(10),
            ..Default::default()
        },
        service: "service.ui.shell".into(),
        plugin_id: String::new(),
        action_id: "set_view".into(),
        payload: json!({"view": "settings", "tab": id}),
        context_menu: vec![],
        children: vec![
            nodes::icon(icon, 18, UiTone::Default),
            text,
            nodes::icon("chevron-right", 16, UiTone::Muted),
        ],
    }
}
