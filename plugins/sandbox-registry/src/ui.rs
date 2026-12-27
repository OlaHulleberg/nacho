use nacho_contracts::sandbox::{
    ListSandboxesRes, LoadBalanceStrategy, SandboxActionButton, SandboxConfigField,
    SandboxProviderView, SandboxReadiness, UsageSource,
};
use nacho_contracts::ui::{
    Align, Axis, BorderSide, ButtonVariant, Justify, NodeStyle, SurfaceBg, TextSize, UiNode, UiTone,
};
use serde_json::{Value, json};

use crate::manifest::{ID, UI_SERVICE};

const STRATEGIES: [(LoadBalanceStrategy, &str); 4] = [
    (LoadBalanceStrategy::HeadroomWeighted, "Headroom Weighted"),
    (LoadBalanceStrategy::RoundRobin, "Round Robin"),
    (LoadBalanceStrategy::PriorityFailover, "Priority Failover"),
    (LoadBalanceStrategy::Manual, "Manual"),
];

const MARGIN_STEPS: [u8; 4] = [80, 90, 95, 100];

struct Btn<'a> {
    id: String,
    label: String,
    icon: &'a str,
    variant: ButtonVariant,
    service: &'a str,
    plugin_id: &'a str,
    action_id: &'a str,
    payload: Value,
    field_ids: Vec<String>,
}

impl<'a> Btn<'a> {
    fn ui(id: impl Into<String>, label: impl Into<String>, action_id: &'a str) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: "sliders",
            variant: ButtonVariant::Secondary,
            service: UI_SERVICE,
            plugin_id: ID,
            action_id,
            payload: Value::Null,
            field_ids: Vec::new(),
        }
    }

    fn target(mut self, service: &'a str, plugin_id: &'a str) -> Self {
        self.service = service;
        self.plugin_id = plugin_id;
        self
    }

    fn icon(mut self, icon: &'a str) -> Self {
        self.icon = icon;
        self
    }

    fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    fn payload(mut self, payload: Value) -> Self {
        self.payload = payload;
        self
    }

    fn fields(mut self, field_ids: Vec<String>) -> Self {
        self.field_ids = field_ids;
        self
    }

    fn build(self) -> UiNode {
        UiNode::ActionButton {
            hold_menu: Vec::new(),
            id: self.id,
            label: Some(self.label),
            icon: Some(self.icon.to_owned()),
            tooltip: None,
            variant: self.variant,
            service: self.service.to_owned(),
            plugin_id: self.plugin_id.to_owned(),
            action_id: self.action_id.to_owned(),
            payload: self.payload,
            field_ids: self.field_ids,
            disabled: false,
            loading: false,
        }
    }
}

pub(crate) fn render_settings_page(snapshot: &ListSandboxesRes) -> UiNode {
    let mut children = vec![header_row(snapshot), strategy_card(snapshot)];
    if snapshot.providers.is_empty() {
        children.push(empty_card());
    } else {
        for view in &snapshot.providers {
            children.push(provider_card(view, snapshot));
        }
    }
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(16),
            ..NodeStyle::default()
        },
        children,
    )
}

fn header_row(snapshot: &ListSandboxesRes) -> UiNode {
    let subtitle = format!(
        "Load-balance container/VM execution across sandbox providers within monthly included plans (period: {}).",
        snapshot.period
    );
    let title_col = boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(4),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            bold("Sandboxes & Budgets", TextSize::Lg, UiTone::Default),
            text(subtitle, TextSize::Sm, UiTone::Muted),
        ],
    );
    let check_all = Btn::ui("sandbox-probe-all", "Check usage", "probe_all")
        .icon("refresh-cw")
        .build();
    justify_row(12, Justify::Between, vec![title_col, check_all])
}

fn strategy_card(snapshot: &ListSandboxesRes) -> UiNode {
    let buttons: Vec<UiNode> = STRATEGIES
        .iter()
        .map(|(strategy, label)| {
            let variant = if snapshot.strategy == *strategy {
                ButtonVariant::Primary
            } else {
                ButtonVariant::Secondary
            };
            Btn::ui(
                format!("sandbox-strategy-{label}"),
                *label,
                "set_strategy",
            )
            .icon("shuffle")
            .variant(variant)
            .payload(json!({ "strategy": strategy }))
            .build()
        })
        .collect();
    boxed(
        card_style(),
        vec![
            bold("Load-Balancing Strategy", TextSize::Sm, UiTone::Default),
            text(
                "New sessions route across eligible within-budget providers; active sessions stay sticky to their VM.",
                TextSize::Xs,
                UiTone::Muted,
            ),
            UiNode::Row {
                gap: 8,
                children: buttons,
            },
        ],
    )
}

fn empty_card() -> UiNode {
    UiNode::Card {
        title: Some("No sandbox providers active".to_owned()),
        tone: UiTone::Muted,
        children: vec![text(
            "Enable a sandbox provider plugin from Plugins to route heavy container/VM commands.",
            TextSize::Sm,
            UiTone::Muted,
        )],
    }
}

fn provider_card(view: &SandboxProviderView, snapshot: &ListSandboxesRes) -> UiNode {
    let mut rows = vec![
        provider_header(view, snapshot),
        meter_summary(view),
        budget_controls(view),
    ];
    for field in &view.provider.config_fields {
        rows.push(config_field_row(view, field));
    }
    if !view.provider.actions.is_empty() {
        let buttons: Vec<UiNode> = view
            .provider
            .actions
            .iter()
            .map(|act| provider_action_button(view, act))
            .collect();
        rows.push(UiNode::Row {
            gap: 8,
            children: buttons,
        });
    }
    boxed(card_style(), rows)
}

fn provider_header(view: &SandboxProviderView, snapshot: &ListSandboxesRes) -> UiNode {
    let left = boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(3),
            flex_grow: Some(1),
            ..NodeStyle::default()
        },
        vec![
            UiNode::Row {
                gap: 8,
                children: provider_title_items(view, snapshot),
            },
            text(&view.provider.description, TextSize::Xs, UiTone::Muted),
        ],
    );
    let probe = Btn::ui(
        format!("sandbox-probe-{}", view.provider.id),
        "Check",
        "probe_one",
    )
    .icon("refresh-cw")
    .variant(ButtonVariant::Ghost)
    .payload(json!({ "provider_id": view.provider.id }))
    .build();
    let toggle = UiNode::ToggleSwitch {
        id: format!("sandbox-enable-{}", view.provider.id),
        label: Some("Enabled".to_owned()),
        checked: view.budget.enabled,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "toggle_enabled".to_owned(),
        payload: json!({
            "provider_id": view.provider.id,
            "enabled": !view.budget.enabled,
        }),
    };
    justify_row(
        10,
        Justify::Between,
        vec![
            left,
            UiNode::Row {
                gap: 8,
                children: vec![probe, toggle],
            },
        ],
    )
}

fn provider_title_items(view: &SandboxProviderView, snapshot: &ListSandboxesRes) -> Vec<UiNode> {
    let (status_label, status_tone) = readiness_badge(view);
    let mut items = vec![
        bold(&view.provider.label, TextSize::Base, UiTone::Default),
        UiNode::Badge {
            label: status_label,
            tone: status_tone,
        },
    ];
    if let Some(plan) = &view.budget.plan_label {
        items.push(UiNode::Badge {
            label: plan.clone(),
            tone: UiTone::Muted,
        });
    }
    if snapshot.strategy == LoadBalanceStrategy::Manual
        && snapshot.pinned_provider_id.as_deref() == Some(view.provider.id.as_str())
    {
        items.push(UiNode::Badge {
            label: "Pinned".to_owned(),
            tone: UiTone::Accent,
        });
    }
    items
}

fn meter_summary(view: &SandboxProviderView) -> UiNode {
    let rem = view.usage.remaining_included_pct;
    let tone = if rem <= 10 {
        UiTone::Danger
    } else if rem <= 25 {
        UiTone::Warning
    } else {
        UiTone::Success
    };
    let source_tag = match view.usage.source {
        UsageSource::Reconciled => "live",
        UsageSource::Estimated => "est",
    };
    let mut parts = vec![format!("{rem}% included headroom remaining ({source_tag})")];
    if let Some(spec) = &view.provider.instance_spec {
        parts.push(spec.clone());
    }
    if view.usage.active_instances > 0 {
        parts.push(format!("{} active", view.usage.active_instances));
    }
    let detail = format_meter_detail(view);
    let mut lines = vec![bold(parts.join(" · "), TextSize::Xs, tone)];
    if !detail.is_empty() {
        lines.push(text(detail, TextSize::Xs, UiTone::Muted));
    }
    if let Some(reason) = &view.eligibility_reason {
        lines.push(text(reason.clone(), TextSize::Xs, UiTone::Warning));
    }
    if let Some(note) = &view.usage.note {
        lines.push(text(note.clone(), TextSize::Xs, UiTone::Muted));
    }
    boxed(
        NodeStyle {
            axis: Axis::Vertical,
            gap: Some(3),
            ..NodeStyle::default()
        },
        lines,
    )
}

fn format_meter_detail(view: &SandboxProviderView) -> String {
    let mut items = Vec::new();
    if let Some(total) = view
        .usage
        .reconciled_included_vm_seconds
        .or(view.budget.included_vm_seconds)
    {
        let rem = view
            .usage
            .reconciled_remaining_vm_seconds
            .unwrap_or_else(|| total.saturating_sub(view.usage.billed_vm_seconds));
        items.push(format!(
            "VM time: {:.1}/{:.1} hr left",
            rem as f64 / 3600.0,
            total as f64 / 3600.0
        ));
    }
    if let Some(total) = view.budget.included_vcpu_seconds {
        items.push(format!(
            "vCPU: {:.1}/{:.0} min",
            view.usage.vcpu_seconds as f64 / 60.0,
            total as f64 / 60.0
        ));
    }
    if let Some(total) = view.budget.included_gib_seconds {
        items.push(format!(
            "RAM: {:.2}/{:.0} GiB-hr",
            view.usage.gib_seconds as f64 / 3600.0,
            total as f64 / 3600.0
        ));
    }
    if let Some(total) = view.budget.included_disk_gb_seconds {
        items.push(format!(
            "Disk: {:.1}/{:.0} GB-hr",
            view.usage.disk_gb_seconds as f64 / 3600.0,
            total as f64 / 3600.0
        ));
    }
    if let Some(cap) = view.budget.included_credits_cents {
        items.push(format!(
            "Est. credit: ${:.2}/${:.2}",
            view.usage.estimated_spend_cents as f64 / 100.0,
            cap as f64 / 100.0
        ));
    }
    items.join(" · ")
}

fn budget_controls(view: &SandboxProviderView) -> UiNode {
    let mut items: Vec<UiNode> = MARGIN_STEPS
        .iter()
        .map(|cap| {
            let variant = if view.budget.safety_margin_pct == *cap {
                ButtonVariant::Primary
            } else {
                ButtonVariant::Ghost
            };
            Btn::ui(
                format!("sandbox-cap-{}-{cap}", view.provider.id),
                format!("Cap {cap}%"),
                "set_safety_margin",
            )
            .icon("shield")
            .variant(variant)
            .payload(json!({ "provider_id": view.provider.id, "safety_margin_pct": cap }))
            .build()
        })
        .collect();
    items.push(UiNode::ToggleSwitch {
        id: format!("sandbox-overage-{}", view.provider.id),
        label: Some("Allow overage".to_owned()),
        checked: view.budget.allow_overage,
        service: UI_SERVICE.to_owned(),
        plugin_id: ID.to_owned(),
        action_id: "toggle_overage".to_owned(),
        payload: json!({
            "provider_id": view.provider.id,
            "allow_overage": !view.budget.allow_overage,
        }),
    });
    items.push(
        Btn::ui(
            format!("sandbox-pin-{}", view.provider.id),
            "Pin",
            "pin_provider",
        )
        .icon("pin")
        .variant(ButtonVariant::Ghost)
        .payload(json!({ "provider_id": view.provider.id }))
        .build(),
    );
    UiNode::Row {
        gap: 6,
        children: items,
    }
}

fn config_field_row(view: &SandboxProviderView, field: &SandboxConfigField) -> UiNode {
    let field_id = format!("sandbox-field-{}-{}", view.provider.id, field.key);
    let input = UiNode::TextInput {
        field_id: field_id.clone(),
        placeholder: field.placeholder.clone(),
        value: field.current_value.clone().unwrap_or_default(),
        icon: Some(if field.secret { "key" } else { "sliders" }.to_owned()),
        shortcut_hint: None,
        masked: field.secret,
        service: view.provider.service.clone(),
        plugin_id: view.provider.plugin_id.clone(),
        submit_action: Some(field.action.clone()),
    };
    let save = Btn::ui(
        format!("sandbox-save-{}-{}", view.provider.id, field.key),
        "Save",
        &field.action,
    )
    .target(&view.provider.service, &view.provider.plugin_id)
    .icon("check")
    .payload(json!({ "field": field.key }))
    .fields(vec![field_id])
    .build();
    UiNode::Row {
        gap: 8,
        children: vec![text(&field.label, TextSize::Xs, UiTone::Muted), input, save],
    }
}

fn provider_action_button(view: &SandboxProviderView, act: &SandboxActionButton) -> UiNode {
    Btn::ui(
        format!("sandbox-act-{}-{}", view.provider.id, act.id),
        &act.label,
        &act.action,
    )
    .target(&view.provider.service, &view.provider.plugin_id)
    .icon(act.icon.as_deref().unwrap_or("sliders"))
    .payload(act.payload.clone().unwrap_or(Value::Null))
    .build()
}

fn readiness_badge(view: &SandboxProviderView) -> (String, UiTone) {
    match view.provider.readiness {
        SandboxReadiness::Ready if view.eligible => ("Eligible".to_owned(), UiTone::Success),
        SandboxReadiness::Ready => ("Capped".to_owned(), UiTone::Warning),
        SandboxReadiness::NeedsAuth => ("Needs setup".to_owned(), UiTone::Muted),
        SandboxReadiness::Error => ("Error".to_owned(), UiTone::Danger),
    }
}

fn card_style() -> NodeStyle {
    NodeStyle {
        axis: Axis::Vertical,
        gap: Some(10),
        padding_x: Some(16),
        padding_y: Some(14),
        bg: Some(SurfaceBg::Card),
        border: Some(BorderSide::All),
        radius: Some(10),
        ..NodeStyle::default()
    }
}

fn boxed(style: NodeStyle, children: Vec<UiNode>) -> UiNode {
    UiNode::Box { style, children }
}

fn justify_row(gap: u16, justify: Justify, children: Vec<UiNode>) -> UiNode {
    boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(gap),
            align: Some(Align::Center),
            justify: Some(justify),
            ..NodeStyle::default()
        },
        children,
    )
}

fn text(value: impl Into<String>, size: TextSize, tone: UiTone) -> UiNode {
    UiNode::RichText {
        value: value.into(),
        size,
        tone,
        bold: false,
        mono: false,
        truncate: false,
        color: None,
        size_px: None,
        weight: None,
    }
}

fn bold(value: impl Into<String>, size: TextSize, tone: UiTone) -> UiNode {
    UiNode::RichText {
        value: value.into(),
        size,
        tone,
        bold: true,
        mono: false,
        truncate: false,
        color: None,
        size_px: None,
        weight: None,
    }
}
