use nacho_contracts::acp_remote::{AcpAuthState, AcpHarnessProfile};
use nacho_contracts::ui::{
    Axis, BorderSide, ButtonVariant, DropdownItem, DropdownTriggerStyle, Justify, MenuDivider,
    MenuPlacement, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde_json::json;

use crate::manifest::{ID, UI_SERVICE};
use crate::model::ComputeView;
use crate::ui::primitives::{bold, boxed, hrow, text};

pub(crate) fn render(view: &ComputeView) -> Option<UiNode> {
    if view.providers.is_none() && view.engine.is_none() && view.acp.is_none() {
        return None;
    }
    let mut pickers = Vec::new();
    if let Some(agent_dd) = agent_dropdown(view) {
        pickers.push(bounded_picker(172, agent_dd));
    }
    if !view.is_acp_default()
        && let Some(model_dd) = model_dropdown(view)
    {
        pickers.push(bounded_picker(196, model_dd));
    }
    let top = hrow(
        12,
        Justify::Between,
        vec![
            bold("New threads use", TextSize::Sm, UiTone::Default),
            hrow(8, Justify::End, pickers),
        ],
    );
    Some(boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(12),
            padding_x: Some(16),
            padding_y: Some(14),
            bg: Some(SurfaceBg::Card),
            border: Some(BorderSide::All),
            radius: Some(12),
            ..NodeStyle::default()
        },
        vec![top, UiNode::Divider, route_summary(view)],
    ))
}

fn bounded_picker(max_w: u16, dropdown: UiNode) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            max_width: Some(max_w),
            ..NodeStyle::default()
        },
        vec![dropdown],
    )
}

fn agent_dropdown(view: &ComputeView) -> Option<UiNode> {
    let items = agent_dropdown_items(view);
    if items.is_empty() {
        return None;
    }
    let (label, icon) = active_agent_display(view);
    Some(UiNode::Dropdown {
        id: "agents-default-agent-dd".to_owned(),
        label,
        subtitle: None,
        icon: Some(icon),
        avatar: None,
        status_tone: None,
        variant: ButtonVariant::Secondary,
        trigger_style: DropdownTriggerStyle::Default,
        placement: MenuPlacement::Bottom,
        menu_animation: None,
        items,
        side_panel: None,
    })
}

fn active_agent_display(view: &ComputeView) -> (String, String) {
    if let Some(harness) = view.active_harness() {
        return (
            harness.label.clone(),
            harness.icon.clone().unwrap_or_else(|| "terminal".to_owned()),
        );
    }
    if let Some(engine) = &view.engine {
        return (engine.label.clone(), engine.icon.clone());
    }
    ("Select agent".to_owned(), "sparkles".to_owned())
}

fn agent_dropdown_items(view: &ComputeView) -> Vec<DropdownItem> {
    let mut items = Vec::new();
    if let Some(item) = engine_dropdown_item(view) {
        items.push(item);
    }
    if let Some(acp) = &view.acp {
        let host_ready = view.active_host_ready();
        for (idx, h) in acp.harnesses.iter().enumerate() {
            let divider = if idx == 0 && !items.is_empty() {
                MenuDivider::Before
            } else {
                MenuDivider::None
            };
            items.push(harness_dropdown_item(view, h, host_ready, divider));
        }
    }
    items
}

fn engine_dropdown_item(view: &ComputeView) -> Option<DropdownItem> {
    let engine = view.engine.as_ref()?;
    let ready_apis = view.ready_api_providers().len();
    let subtitle = if ready_apis > 0 {
        format!("{ready_apis} model {}", plural(ready_apis, "provider", "providers"))
    } else {
        "Connect a model provider below".to_owned()
    };
    Some(DropdownItem {
        id: "agents-pick-engine".to_owned(),
        label: engine.label.clone(),
        subtitle: Some(subtitle),
        icon: Some(engine.icon.clone()),
        badge: None,
        group: None,
        group_icon: None,
        divider: MenuDivider::None,
        active: !view.is_acp_default() && ready_apis > 0,
        disabled: ready_apis == 0,
        tone: UiTone::Default,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "select_default_agent".to_owned(),
        payload: json!({ "kind": "engine" }),
        pin: None,
    })
}

fn harness_dropdown_item(
    view: &ComputeView,
    h: &AcpHarnessProfile,
    host_ready: bool,
    divider: MenuDivider,
) -> DropdownItem {
    let auth = view.auth_for(&h.id);
    let signed_in = auth.is_some_and(|st| st.state == AcpAuthState::SignedIn);
    let subtitle = if !host_ready {
        "Connect an agent host first".to_owned()
    } else if !signed_in {
        "Sign in below to use".to_owned()
    } else if !h.enabled {
        "Hidden from model picker".to_owned()
    } else {
        auth.and_then(|st| st.identity.clone())
            .unwrap_or_else(|| "Signed in".to_owned())
    };
    DropdownItem {
        id: format!("agents-pick-harness-{}", h.id),
        label: h.label.clone(),
        subtitle: Some(subtitle),
        icon: Some(h.icon.clone().unwrap_or_else(|| "terminal".to_owned())),
        badge: None,
        group: None,
        group_icon: None,
        divider,
        active: view.active_harness().is_some_and(|cur| cur.id == h.id),
        disabled: !h.enabled || !host_ready || !signed_in,
        tone: UiTone::Default,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "select_default_agent".to_owned(),
        payload: json!({ "kind": "harness", "harness_id": h.id }),
        pin: None,
    }
}

fn model_dropdown(view: &ComputeView) -> Option<UiNode> {
    let state = view.providers.as_ref()?;
    let items = model_dropdown_items(view, state);
    if items.is_empty() {
        return None;
    }
    let label = if state.active_model.is_empty() {
        "Choose model".to_owned()
    } else {
        short_model_name(&state.active_model)
    };
    let icon = view
        .active_api_provider()
        .and_then(|p| p.icon.clone())
        .or_else(|| Some("sparkles".to_owned()));
    Some(UiNode::Dropdown {
        id: "agents-default-model-dd".to_owned(),
        label,
        subtitle: None,
        icon,
        avatar: None,
        status_tone: None,
        variant: ButtonVariant::Secondary,
        trigger_style: DropdownTriggerStyle::Default,
        placement: MenuPlacement::Bottom,
        menu_animation: None,
        items,
        side_panel: None,
    })
}

fn model_dropdown_items(
    view: &ComputeView,
    state: &nacho_contracts::providers::ProviderStateRes,
) -> Vec<DropdownItem> {
    let mut items = Vec::new();
    for provider in view.ready_api_providers() {
        for model in &provider.models {
            let active = state.active_provider_id == provider.id && state.active_model == *model;
            items.push(DropdownItem {
                id: format!("agents-model-{}-{model}", provider.id),
                label: short_model_name(model),
                subtitle: None,
                icon: provider.icon.clone(),
                badge: None,
                group: Some(provider.label.clone()),
                group_icon: provider.icon.clone(),
                divider: MenuDivider::None,
                active,
                disabled: false,
                tone: UiTone::Default,
                service: UI_SERVICE.to_owned(),
                plugin_id: ID.to_owned(),
                action_id: "select_default_model".to_owned(),
                payload: json!({ "provider_id": provider.id, "model": model }),
                pin: None,
            });
        }
    }
    items
}

fn route_summary(view: &ComputeView) -> UiNode {
    let (thinks_with, runs_on) = if let Some(harness) = view.active_harness() {
        let auth = view
            .auth_for(&harness.id)
            .and_then(|st| st.identity.clone())
            .unwrap_or_else(|| "Own sign-in".to_owned());
        let host = view
            .active_acp_host()
            .map_or_else(|| "No host".to_owned(), |h| h.label.clone());
        (auth, host)
    } else {
        let provider = view
            .active_api_provider()
            .map_or_else(|| "Not configured".to_owned(), |p| p.label.clone());
        let rt = view
            .default_runtime()
            .map_or_else(|| "This machine".to_owned(), |r| r.label.clone());
        (provider, rt)
    };
    let mut parts = vec![
        format!("Thinks with {thinks_with}"),
        format!("Runs on {runs_on}"),
    ];
    if let Some(sb) = view.sandbox_routing_label() {
        parts.push(format!("Heavy commands: {sb}"));
    }
    text(parts.join("  ·  "), TextSize::Xs, UiTone::Muted)
}

fn short_model_name(raw: &str) -> String {
    raw.rsplit('/').next().unwrap_or(raw).to_owned()
}

fn plural<'a>(count: usize, one: &'a str, many: &'a str) -> &'a str {
    if count == 1 { one } else { many }
}
