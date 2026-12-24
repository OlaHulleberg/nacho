use super::*;
use nacho_contracts::ui::UiFormFactor;

pub(super) fn section(studio: &StudioState, client_context: Option<&UiClientContext>) -> UiNode {
    let mobile = client_context.is_some_and(|context| context.form_factor == UiFormFactor::Mobile);
    let subtitle = if mobile {
        "Choose a reading theme and artwork."
    } else {
        "Choose a reading theme and window style."
    };
    let heading = section_title("Appearance", subtitle);
    let themes = nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(12),
            ..Default::default()
        },
        vec![
            theme_choice(studio, "light", "Day"),
            theme_choice(studio, "dark", "Night"),
        ],
    );
    let mut rows = Vec::new();
    if !mobile {
        rows.push(group_row(vec![titlebar_row(studio)]));
        rows.push(UiNode::Divider);
    }
    let artwork = toggle_setting_row(ToggleRowSpec {
        id: "settings-artwork",
        title: "Landscape artwork",
        subtitle: "Show a landscape in new threads. Motion preferences stay the same.",
        payload: json!({}),
        checked: crate::art::enabled(studio),
        service: SERVICE,
        action_id: "set_artwork",
    });
    rows.push(group_row(vec![artwork]));
    let card = nodes::boxed(settings_group_style(), rows);
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(16),
            ..NodeStyle::default()
        },
        vec![heading, themes, card],
    )
}

fn titlebar_row(studio: &StudioState) -> UiNode {
    toggle_setting_row(ToggleRowSpec {
        id: "settings-system-titlebar",
        title: "System titlebar",
        subtitle: "Desktop only. Use the window controls supplied by your operating system.",
        payload: json!({}),
        checked: studio.use_system_titlebar,
        service: "service.ui.shell",
        action_id: "set_system_titlebar",
    })
}

fn theme_choice(studio: &StudioState, mode: &str, label: &str) -> UiNode {
    let active = studio.theme_mode == mode;
    let mut copy = vec![nodes::bold(label, TextSize::Base, UiTone::Default)];
    if active {
        copy.push(nodes::icon("check", 16, UiTone::Accent));
    }
    let choice = UiNode::Clickable {
        id: format!("theme-{mode}"),
        active,
        style: settings_group_style(),
        service: "service.ui.theme".into(),
        plugin_id: String::new(),
        action_id: "set_mode".into(),
        payload: json!({"mode":mode}),
        context_menu: vec![],
        children: vec![
            crate::art::Scene::Cover(0).image(&format!("theme-preview-{mode}"), mode == "dark", 96),
            group_row(vec![nodes::justify_row(8, Justify::Between, copy)]),
        ],
    };
    nodes::boxed(
        NodeStyle {
            flex_grow: Some(1),
            radius: Some(12),
            ..Default::default()
        },
        vec![choice],
    )
}
