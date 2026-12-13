use super::*;

pub(super) fn section(studio: &StudioState) -> UiNode {
    let heading = section_title("Appearance", "Choose a reading theme and window style.");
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
    let titlebar_row = toggle_setting_row(ToggleRowSpec {
        id: "settings-system-titlebar",
        title: "System titlebar",
        subtitle: "Desktop only. Use the window controls supplied by your operating system.",
        payload: json!({}),
        checked: studio.use_system_titlebar,
        service: "service.ui.shell",
        action_id: "set_system_titlebar",
    });
    let artwork = toggle_setting_row(ToggleRowSpec {
        id: "settings-artwork",
        title: "Landscape artwork",
        subtitle: "Show a landscape in new threads. Motion preferences stay the same.",
        payload: json!({}),
        checked: crate::art::enabled(studio),
        service: SERVICE,
        action_id: "set_artwork",
    });
    let card = nodes::boxed(
        settings_group_style(),
        vec![
            group_row(vec![titlebar_row]),
            UiNode::Divider,
            group_row(vec![artwork]),
        ],
    );
    nodes::boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(16),
            ..NodeStyle::default()
        },
        vec![heading, themes, card],
    )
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
            padding_x: Some(2),
            padding_y: Some(2),
            bg: active.then_some(SurfaceBg::Accent),
            ..Default::default()
        },
        vec![choice],
    )
}
