mod breakdown;
mod chart;
mod limits;
mod metrics;
mod mix;
mod primitives;

use std::collections::BTreeMap;

use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, ScrollMode, SurfaceBg, TextSize,
    UiNode, UiTone, WindowRegion,
};
use nacho_contracts::usage::UsageLimitSnapshot;
use serde_json::json;

use crate::manifest::UI_SHELL_SERVICE;
use crate::math::UsageSummary;
use crate::render::primitives::{
    SegItem, bold, boxed, dropdown_item, filter_dropdown, hrow, segmented, text,
};
use crate::store::{UsagePeriod, UsageTab, UsageViewState};
use metrics::Metric;

pub(crate) struct UsageRenderData<'a> {
    pub state: &'a UsageViewState,
    pub snapshots: &'a [UsageLimitSnapshot],
    pub summary: &'a UsageSummary,
    pub env_options: &'a [String],
    pub provider_options: &'a BTreeMap<String, String>,
    pub now_ms: u64,
}

pub(crate) fn render_page(data: &UsageRenderData<'_>) -> UiNode {
    let header = render_header(data);
    let content = match data.state.tab {
        UsageTab::Limits => limits::render_limits_tab(data),
        UsageTab::Cost => metrics::render_metrics_tab(data, Metric::Cost),
        UsageTab::Tokens => metrics::render_metrics_tab(data, Metric::Tokens),
    };
    let scroll = UiNode::Scroll {
        id: format!("usage-scroll-{:?}", data.state.tab),
        style: NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            padding_x: Some(32),
            padding_y: Some(28),
            ..NodeStyle::default()
        },
        mode: ScrollMode::Standard,
        on_near_start: None,
        on_near_end: None,
        children: vec![boxed(
            NodeStyle {
                axis: Axis::Vertical,
                max_width: Some(920),
                center_x: true,
                gap: Some(16),
                ..NodeStyle::default()
            },
            vec![content],
        )],
    };

    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            flex_grow: Some(1),
            full_height: true,
            bg: Some(SurfaceBg::Canvas),
            ..NodeStyle::default()
        },
        vec![header, scroll],
    )
}

fn render_header(data: &UsageRenderData<'_>) -> UiNode {
    let title = page_title();
    let filters = filters(data);
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            justify: Some(Justify::Center),
            gap: Some(4),
            padding_x: Some(20),
            padding_y: Some(12),
            bg: Some(SurfaceBg::Panel),
            border: Some(BorderSide::Bottom),
            window_region: WindowRegion::Drag,
            ..NodeStyle::default()
        },
        vec![
            title,
            filters,
            UiNode::Spacer,
            boxed(
                NodeStyle {
                    width: Some(216),
                    align: Some(Align::End),
                    ..NodeStyle::default()
                },
                vec![metric_tabs(data.state.tab)],
            ),
        ],
    )
}

fn page_title() -> UiNode {
    let back = UiNode::ActionButton {
        id: "usage-back".to_owned(),
        label: None,
        icon: Some("arrow-left".to_owned()),
        tooltip: Some("Back".to_owned()),
        variant: ButtonVariant::Icon,
        service: UI_SHELL_SERVICE.to_owned(),
        plugin_id: "nacho.ui.shell".to_owned(),
        action_id: "back".to_owned(),
        payload: json!({}),
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    };
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            width: Some(96),
            gap: Some(10),
            align: Some(Align::Center),
            ..NodeStyle::default()
        },
        vec![
            back,
            bold("Usage", TextSize::Base, UiTone::Default),
            text("/", TextSize::Sm, UiTone::Muted),
        ],
    )
}

fn filters(data: &UsageRenderData<'_>) -> UiNode {
    hrow(
        4,
        Justify::Start,
        vec![
            env_dropdown(data.state.env_filter.as_deref(), data.env_options),
            text("/", TextSize::Sm, UiTone::Muted),
            provider_dropdown(data.state.provider_filter.as_deref(), data.provider_options),
        ],
    )
}

fn env_dropdown(selected: Option<&str>, options: &[String]) -> UiNode {
    let label = selected.unwrap_or("All environments");
    let mut items = vec![dropdown_item(
        "usage-env-all",
        "All environments",
        selected.is_none(),
        "set_env",
        json!({ "env": null }),
    )];
    for env in options {
        items.push(dropdown_item(
            &format!("usage-env-{env}"),
            env,
            selected == Some(env.as_str()),
            "set_env",
            json!({ "env": env }),
        ));
    }
    filter_dropdown("usage-env-filter", label, items)
}

fn provider_dropdown(selected: Option<&str>, options: &BTreeMap<String, String>) -> UiNode {
    let label = selected
        .and_then(|id| options.get(id).map(String::as_str).or(Some(id)))
        .unwrap_or("All providers");
    let mut items = vec![dropdown_item(
        "usage-provider-all",
        "All providers",
        selected.is_none(),
        "set_provider",
        json!({ "provider": null }),
    )];
    for (id, display) in options {
        items.push(dropdown_item(
            &format!("usage-provider-{id}"),
            display,
            selected == Some(id.as_str()),
            "set_provider",
            json!({ "provider": id }),
        ));
    }
    filter_dropdown("usage-provider-filter", label, items)
}

fn period_selector(active: UsagePeriod) -> UiNode {
    let periods = [
        UsagePeriod::H24,
        UsagePeriod::D7,
        UsagePeriod::D30,
        UsagePeriod::D90,
    ];
    let items = periods
        .into_iter()
        .map(|p| {
            let key = p.as_str();
            SegItem {
                id: format!("usage-period-{key}"),
                label: key.to_owned(),
                active: active == p,
                action_id: "set_period".to_owned(),
                payload: json!({ "period": key }),
            }
        })
        .collect();
    segmented(items)
}

fn metric_tabs(active: UsageTab) -> UiNode {
    let tabs = [
        (UsageTab::Cost, "cost", "Cost"),
        (UsageTab::Tokens, "tokens", "Tokens"),
        (UsageTab::Limits, "limits", "Limits"),
    ];
    let items = tabs
        .into_iter()
        .map(|(tab, key, label)| SegItem {
            id: format!("usage-tab-{key}"),
            label: label.to_owned(),
            active: active == tab,
            action_id: "set_tab".to_owned(),
            payload: json!({ "tab": key }),
        })
        .collect();
    segmented(items)
}

fn provider_color(data: &UsageRenderData<'_>, id: &str) -> &'static str {
    const COLORS: [&str; 6] = [
        "#D78964", "#59B4A5", "#899CDA", "#D8A454", "#B18AC6", "#97B379",
    ];
    let index = data
        .provider_options
        .keys()
        .position(|key| key == id)
        .unwrap_or(0);
    COLORS[index % COLORS.len()]
}
