use super::*;
use crate::art::{self, Scene};

const GUIDES: [(&str, &str, &str, &str); 3] = [
    (
        "The",
        "local",
        "stack",
        "Run models, edit files, and execute code on your own machine.",
    ),
    (
        "Better",
        "together",
        "",
        "Give agents a shared board and split a big job across threads.",
    ),
    (
        "After",
        "hours",
        "",
        "Make a quieter workspace for late nights, long reads, and careful reviews.",
    ),
];

pub(super) fn guide_name(scene: usize) -> String {
    let (lead, emphasis, end, _) = GUIDES[scene % GUIDES.len()];
    if end.is_empty() {
        format!("{lead} {emphasis}")
    } else {
        format!("{lead} {emphasis} {end}")
    }
}

pub(super) fn includes(scene: usize, item: &CatalogItemView) -> bool {
    let keywords: &[&str] = match scene {
        1 => &[
            "swarm",
            "orchestration",
            "collaboration",
            "agent",
            "pull request",
            "board",
        ],
        2 => &["service.ui.", "theme", "workbench", "sidebar", "conversation"],
        _ => &["local", "workspace", "tools", "codemode", "on your machine"],
    };
    let description = format!("{} {} {}", item.name, item.summary, item.provides.join(" ")).to_lowercase();
    keywords.iter().any(|word| description.contains(word))
}

pub(super) fn arrow(id: &str, forward: bool, payload: Value) -> UiNode {
    Action::new(id, SERVICE, "browse_plugins")
        .icon(if forward { "chevron-right" } else { "chevron-left" })
        .tooltip(if forward { "Next" } else { "Previous" })
        .variant(ButtonVariant::Secondary)
        .payload(payload)
        .build()
}

fn title(scene: usize, size: u16, color: Option<&str>) -> UiNode {
    let (lead, emphasis, end, _) = GUIDES[scene];
    let mut parts = vec![
        art::display(lead, size, false, color),
        art::display(emphasis, size, true, color),
    ];
    if !end.is_empty() {
        parts.push(art::display(end, size, false, color));
    }
    nodes::row(size / 5, parts)
}

pub(super) fn hero(index: usize, night: bool, open: bool) -> UiNode {
    let scene = index % GUIDES.len();
    let ink = if night { "#FFF0DB" } else { "#302319" };
    let button = if open {
        Action::new("all-collections", SERVICE, "set_plugin_tab")
            .label("All collections")
            .icon("arrow-left")
            .variant(ButtonVariant::Primary)
            .payload(json!({"tab":"collections"}))
            .build()
    } else {
        Action::new("collection-open", SERVICE, "browse_plugins")
            .label("View collection")
            .icon("arrow-right")
            .variant(ButtonVariant::Primary)
            .payload(json!({"collection":scene}))
            .build()
    };
    let mut actions = vec![button];
    if !open {
        actions.push(UiNode::Spacer);
        actions.push(arrow("collection-prev", false, json!({"slide":(scene+2)%3})));
        actions.push(arrow("collection-next", true, json!({"slide":(scene+1)%3})));
    }
    let copy = nodes::boxed(
        NodeStyle {
            gap: Some(12),
            padding_x: Some(32),
            position: Some(nacho_contracts::ui::PositionSpec::Relative),
            ..Default::default()
        },
        vec![
            colored("FEATURED COLLECTION", ink, 11),
            title(scene, 44, Some(ink)),
            nodes::boxed(
                NodeStyle {
                    max_width: Some(316),
                    ..Default::default()
                },
                vec![colored(GUIDES[scene].3, ink, 15)],
            ),
            nodes::row(8, actions),
        ],
    );
    art::illustrated(272, 18, Scene::Banner(scene).image("feature", night, 272), copy)
}

fn colored(text: &str, color: &str, size: u16) -> UiNode {
    UiNode::RichText {
        value: text.into(),
        size: TextSize::Base,
        tone: UiTone::Default,
        bold: false,
        mono: false,
        truncate: false,
        color: Some(color.into()),
        size_px: Some(size),
        weight: Some(FontWeightSpec::Medium),
    }
}

pub(super) fn gallery(state: &ReposState, night: bool) -> Vec<UiNode> {
    let children = GUIDES
        .iter()
        .enumerate()
        .map(|(i, guide)| {
            let count = state.catalog.iter().filter(|item| includes(i, item)).count();
            let caption = nodes::boxed(
                NodeStyle {
                    padding_x: Some(16),
                    padding_y: Some(18),
                    gap: Some(8),
                    ..Default::default()
                },
                vec![
                    nodes::text(
                        format!("0{}   ·   {count} plugins", i + 1),
                        TextSize::Xs,
                        UiTone::Muted,
                    ),
                    title(i, 24, None),
                    nodes::text(guide.3, TextSize::Sm, UiTone::Muted),
                ],
            );
            UiNode::Clickable {
                id: format!("guide-{i}"),
                active: false,
                service: SERVICE.into(),
                plugin_id: ID.into(),
                action_id: "browse_plugins".into(),
                payload: json!({"collection":i}),
                context_menu: vec![],
                style: NodeStyle {
                    full_height: true,
                    overflow: Some(nacho_contracts::ui::OverflowMode::Hidden),
                    ..group_style()
                },
                children: vec![
                    Scene::Cover(i).image(&format!("guide-art-{i}"), night, 160),
                    caption,
                ],
            }
        })
        .collect();
    vec![
        art::display("Collections", 34, false, None),
        UiNode::Grid {
            columns: 3,
            gap: 16,
            children,
        },
    ]
}
