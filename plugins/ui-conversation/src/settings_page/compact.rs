use super::*;

pub(super) fn page(tab: &str, children: Vec<UiNode>) -> Vec<UiNode> {
    let back = if tab == INDEX {
        let close = Action::new("settings-close", "service.ui.shell", "back")
            .icon("x")
            .tooltip("Close Settings")
            .variant(ButtonVariant::Icon)
            .payload(json!({"exit_view": "settings"}))
            .build();
        vec![
            close,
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
    vec![bar, scroll(tab, 14, children)]
}

pub(super) fn index(view: &NavView<'_>) -> Vec<UiNode> {
    let mut groups: Vec<UiNode> = sections(view.extras)
        .chunk_by(|a, b| group_name(a.3) == group_name(b.3))
        .map(|entries| group(view, entries))
        .collect();
    groups.push(session_actions(settings_group_style()));
    groups
}

fn group_name(order: i32) -> &'static str {
    match order {
        ..30 => "Account",
        30..60 => "Workspace",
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
        "account" => Some("Sign-in and paired devices".into()),
        "agents" => Some("Models, compute and global instructions".into()),
        "integrations" => Some("Connected services".into()),
        "system" => Some("Updates and advanced settings".into()),
        "workspaces" => Some(match view.projects.projects.len() {
            0 => "Connect a workspace".into(),
            1 => "1 workspace".into(),
            count => format!("{count} workspaces"),
        }),
        "general" => {
            let artwork = if crate::art::enabled(view.studio) {
                "on"
            } else {
                "off"
            };
            builtin_nav_badge(id, view).map(|theme| format!("{theme} theme · Artwork {artwork}"))
        }
        "permissions" => Some("Permission mode and approvals".into()),
        _ => None,
    }
}

pub(super) fn row(id: &str, label: &str, icon: &str, hint: Option<String>) -> UiNode {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn find_by_id<'a>(node: &'a UiNode, target: &str) -> Option<&'a UiNode> {
        match node {
            UiNode::ActionButton { id, .. } if id == target => Some(node),
            UiNode::Box { children, .. }
            | UiNode::Clickable { children, .. }
            | UiNode::Scroll { children, .. }
            | UiNode::Overlay { children, .. }
            | UiNode::Column { children, .. }
            | UiNode::Row { children, .. }
            | UiNode::Grid { children, .. }
            | UiNode::Card { children, .. }
            | UiNode::Collapsible { children, .. } => {
                children.iter().find_map(|child| find_by_id(child, target))
            }
            UiNode::SplitPane { first, second, .. } => {
                find_by_id(first, target).or_else(|| find_by_id(second, target))
            }
            _ => None,
        }
    }

    #[test]
    fn compact_index_uses_exit_button_for_settings() {
        let nodes = page(INDEX, Vec::new());
        let close = nodes
            .iter()
            .find_map(|node| find_by_id(node, "settings-close"))
            .expect("settings-close button");
        let UiNode::ActionButton {
            icon,
            tooltip,
            service,
            action_id,
            payload,
            ..
        } = close
        else {
            panic!("expected action button");
        };
        assert_eq!(icon.as_deref(), Some("x"));
        assert_eq!(tooltip.as_deref(), Some("Close Settings"));
        assert_eq!(service, "service.ui.shell");
        assert_eq!(action_id, "back");
        assert_eq!(*payload, json!({"exit_view": "settings"}));
    }

    #[test]
    fn compact_subpage_keeps_back_to_settings_index() {
        let nodes = page("general", Vec::new());
        let back = nodes
            .iter()
            .find_map(|node| find_by_id(node, "settings-back"))
            .expect("settings-back button");
        let UiNode::ActionButton {
            icon,
            label,
            service,
            action_id,
            payload,
            ..
        } = back
        else {
            panic!("expected action button");
        };
        assert_eq!(icon.as_deref(), Some("arrow-left"));
        assert_eq!(label.as_deref(), Some("Settings"));
        assert_eq!(service, "service.ui.shell");
        assert_eq!(action_id, "set_view");
        assert_eq!(*payload, json!({"view": "settings", "tab": INDEX}));
    }
}
