use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    Anchor, AnyElement, App, Bounds, FontWeight, InteractiveElement as _, IntoElement,
    MouseDownEvent, ParentElement as _, Pixels, SharedString, StatefulInteractiveElement as _,
    Styled as _, anchored, deferred, div, point, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, Textarea};
use gpui_component::switch::Switch;
use gpui_component::{
    Disableable as _, FocusableExt as _, Icon, Selectable as _, Sizable as _, Size, h_flex,
    v_flex,
};
use nacho_contracts::ui::{ButtonVariant, DropdownItem, UiActionReq, UiNode, UiTone};
use serde_json::{Value, json};

use crate::app::{ComposerSpec, NachoApp, TextInputSpec};
use crate::render_anim::apply_animation;
use crate::theme::NachoPalette;
use crate::ui_renderer::{RenderCtx, render_children, tone_badge_colors, tone_fg};

pub fn render_control_node(
    rctx: &mut RenderCtx<'_, '_>,
    node: &UiNode,
    path: &str,
) -> AnyElement {
    match node {
        UiNode::Dropdown { .. } => render_dropdown(rctx, node, path),
        UiNode::Button { .. } => render_button(rctx, node, path),
        UiNode::ActionButton { .. } => render_action_button(rctx, node, path),
        UiNode::ListItem { .. } => render_list_item(rctx, node, path),
        UiNode::ToggleSwitch { .. } => render_toggle_switch(rctx, node, path),
        UiNode::Collapsible { .. } => render_collapsible(rctx, node, path),
        UiNode::TextInput { .. } => render_text_input(rctx, node),
        UiNode::Composer { .. } => render_composer(rctx, node, path),
        _ => div().into_any_element(),
    }
}

fn render_button(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let UiNode::Button {
        label,
        action_id,
        tone,
        payload,
    } = node
    else {
        return div().into_any_element();
    };
    let req = UiActionReq {
        surface_id: String::new(),
        plugin_id: String::new(),
        service: String::new(),
        action_id: action_id.clone(),
        payload: payload.clone(),
    };
    let btn = Button::new(SharedString::from(format!("ui-btn-{path}-{action_id}")))
        .compact()
        .with_size(Size::Small)
        .label(label.clone());
    let styled = match tone {
        UiTone::Accent => btn.primary(),
        UiTone::Danger => btn.danger(),
        UiTone::Muted => btn.ghost(),
        UiTone::Default | UiTone::Success | UiTone::Warning => btn.secondary(),
    };
    styled
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            this.dispatch_ui_action(req.clone(), cx);
        }))
        .into_any_element()
}

fn render_action_button(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let UiNode::ActionButton {
        id,
        label,
        icon,
        variant,
        service,
        plugin_id,
        action_id,
        payload,
        field_ids,
        disabled,
    } = node
    else {
        return div().into_any_element();
    };
    let base_req = UiActionReq {
        surface_id: id.clone(),
        plugin_id: plugin_id.clone(),
        service: service.clone(),
        action_id: action_id.clone(),
        payload: payload.clone(),
    };
    if *variant == ButtonVariant::CircleSend {
        return render_circle_send(rctx, node, path, base_req);
    }
    let mut btn = Button::new(SharedString::from(format!("act-{id}-{path}")))
        .with_size(Size::Small)
        .disabled(*disabled);
    if matches!(variant, ButtonVariant::Ghost | ButtonVariant::Icon) || label.is_none() {
        btn = btn.compact();
    }
    if !*disabled {
        btn = btn.cursor_pointer();
    }
    if let Some(text) = label {
        btn = btn.label(text.clone());
    }
    if let Some(icon_name) = icon {
        btn = btn.icon(
            Icon::empty()
                .path(format!("icons/{icon_name}.svg"))
                .size(px(14.)),
        );
    }
    let styled = apply_button_variant(btn, *variant);
    let field_ids = field_ids.clone();
    styled
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            let mut req = base_req.clone();
            if !field_ids.is_empty() {
                req.payload = inject_fields(this, &req.payload, &field_ids, cx);
            }
            this.dispatch_ui_action(req, cx);
        }))
        .into_any_element()
}

fn render_circle_send(
    rctx: &mut RenderCtx<'_, '_>,
    node: &UiNode,
    path: &str,
    base_req: UiActionReq,
) -> AnyElement {
    let UiNode::ActionButton {
        id,
        icon,
        field_ids,
        disabled,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    let palette = rctx.palette;
    let icon_name = icon.as_deref().unwrap_or("arrow-up");
    let icon_color = if *disabled {
        palette.muted
    } else {
        palette.accent_ink
    };
    let bg = if *disabled {
        palette.hover
    } else {
        palette.accent
    };
    let mut el = div()
        .id(SharedString::from(format!("send-{id}-{path}")))
        .size(px(28.))
        .rounded(px(99.))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .bg(bg)
        .child(
            Icon::empty()
                .path(format!("icons/{icon_name}.svg"))
                .size(px(15.))
                .text_color(icon_color),
        );
    if !*disabled {
        let field_ids = field_ids.clone();
        el = el
            .cursor_pointer()
            .hover(move |s| s.bg(palette.accent_hover))
            .on_click(rctx.cx.listener(move |this, _, window, cx| {
                let mut req = base_req.clone();
                if !field_ids.is_empty() {
                    req.payload = inject_fields(this, &req.payload, &field_ids, cx);
                    this.clear_composer_fields(&field_ids, window, cx);
                }
                this.dispatch_ui_action(req, cx);
            }));
    }
    el.into_any_element()
}

fn apply_button_variant(btn: Button, variant: ButtonVariant) -> Button {
    match variant {
        ButtonVariant::Primary | ButtonVariant::CircleSend => btn.primary(),
        ButtonVariant::Secondary => btn.secondary(),
        ButtonVariant::Ghost | ButtonVariant::Icon => btn.ghost(),
        ButtonVariant::Danger => btn.danger(),
    }
}

fn inject_fields(
    app: &NachoApp,
    base_payload: &Value,
    field_ids: &[String],
    cx: &App,
) -> Value {
    let fields = app.collect_field_values(field_ids, cx);
    match base_payload {
        Value::Object(map) => {
            let mut merged = map.clone();
            merged.insert("fields".to_owned(), Value::Object(fields));
            Value::Object(merged)
        }
        _ => json!({ "fields": fields }),
    }
}

fn render_list_item(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let UiNode::ListItem {
        id,
        icon,
        title,
        subtitle,
        trailing,
        badge,
        active,
        service,
        plugin_id,
        action_id,
        payload,
    } = node
    else {
        return div().into_any_element();
    };
    let palette = rctx.palette;
    let req = UiActionReq {
        surface_id: id.clone(),
        plugin_id: plugin_id.clone(),
        service: service.clone(),
        action_id: action_id.clone(),
        payload: payload.clone(),
    };
    let mut row = h_flex()
        .id(SharedString::from(format!("list-item-{id}-{path}")))
        .w_full()
        .items_center()
        .gap_2p5()
        .px_2p5()
        .py_2()
        .rounded_lg()
        .cursor_pointer()
        .bg(if *active {
            palette.hover
        } else {
            gpui::transparent_black()
        })
        .hover(move |s| s.bg(palette.hover))
        .child(render_list_accent_bar(*active, palette));

    if let Some(icon_name) = icon {
        let icon_color = if *active { palette.text } else { palette.muted };
        row = row.child(
            Icon::empty()
                .path(format!("icons/{icon_name}.svg"))
                .size(px(14.))
                .text_color(icon_color),
        );
    }
    row = row.child(render_list_item_text(title, subtitle.as_deref(), *active, palette));
    row = append_list_item_right(row, badge.as_deref(), trailing.as_deref(), palette);
    row.on_click(rctx.cx.listener(move |this, _, _, cx| {
        this.dispatch_ui_action(req.clone(), cx);
    }))
    .into_any_element()
}

fn append_list_item_right(
    mut row: gpui::Stateful<gpui::Div>,
    badge: Option<&str>,
    trailing: Option<&str>,
    palette: NachoPalette,
) -> gpui::Stateful<gpui::Div> {
    if let Some(badge_text) = badge.filter(|b| !b.trim().is_empty()) {
        row = row.child(render_list_item_badge(badge_text, palette));
    }
    if let Some(trailing_text) = trailing.filter(|t| !t.trim().is_empty()) {
        row = row.child(
            div()
                .text_xs()
                .font_family("monospace")
                .text_color(palette.muted)
                .flex_shrink_0()
                .child(trailing_text.to_owned()),
        );
    }
    row
}

fn render_list_accent_bar(active: bool, palette: NachoPalette) -> AnyElement {
    div()
        .w(px(2.))
        .h(px(16.))
        .rounded(px(99.))
        .flex_shrink_0()
        .bg(if active {
            palette.accent
        } else {
            gpui::transparent_black()
        })
        .into_any_element()
}

fn render_list_item_text(
    title: &str,
    subtitle: Option<&str>,
    active: bool,
    palette: NachoPalette,
) -> AnyElement {
    let mut col = v_flex().flex_1().min_w_0().gap_0p5().child(
        div()
            .text_xs()
            .font_weight(if active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(palette.text)
            .truncate()
            .child(title.to_owned()),
    );
    if let Some(sub) = subtitle.filter(|s| !s.trim().is_empty()) {
        col = col.child(
            div()
                .text_xs()
                .text_color(palette.muted)
                .truncate()
                .child(sub.to_owned()),
        );
    }
    col.into_any_element()
}

fn render_list_item_badge(label: &str, palette: NachoPalette) -> AnyElement {
    let (fg, bg) = tone_badge_colors(UiTone::Muted, palette);
    div()
        .px_1p5()
        .py_0p5()
        .rounded(px(99.))
        .bg(bg)
        .border_1()
        .border_color(palette.border)
        .text_xs()
        .text_color(fg)
        .child(label.to_owned())
        .into_any_element()
}

fn render_toggle_switch(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let UiNode::ToggleSwitch {
        id,
        label,
        checked,
        service,
        plugin_id,
        action_id,
        payload,
    } = node
    else {
        return div().into_any_element();
    };
    let req = UiActionReq {
        surface_id: id.clone(),
        plugin_id: plugin_id.clone(),
        service: service.clone(),
        action_id: action_id.clone(),
        payload: payload.clone(),
    };
    let app_entity = rctx.cx.entity().clone();
    let mut switch = Switch::new(SharedString::from(format!("switch-{id}-{path}")))
        .checked(*checked)
        .with_size(Size::Small);
    if let Some(text) = label {
        switch = switch.label(text.clone());
    } else {
        switch = switch.accessibility_label(id.clone());
    }
    switch
        .on_change(move |next, _, cx| {
            let mut next_req = req.clone();
            next_req.payload = match &next_req.payload {
                Value::Object(map) => {
                    let mut merged = map.clone();
                    merged.insert("checked".to_owned(), Value::Bool(*next));
                    Value::Object(merged)
                }
                _ => json!({ "checked": *next }),
            };
            app_entity.update(cx, |this, cx| {
                this.dispatch_ui_action(next_req, cx);
            });
        })
        .into_any_element()
}

fn render_collapsible(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let UiNode::Collapsible {
        id,
        default_open,
        children,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    let palette = rctx.palette;
    let open = rctx.app.is_disclosure_open(id, *default_open);
    let header = render_collapsible_header(rctx, node, path, open);
    let mut container = v_flex().w_full().gap_1().child(header);
    if open && !children.is_empty() {
        let rendered = render_children(rctx, children, path, "d");
        container = container.child(
            v_flex()
                .gap_1p5()
                .pl_4()
                .pt_1()
                .border_l_1()
                .border_color(palette.border)
                .children(rendered),
        );
    }
    container.into_any_element()
}

fn render_collapsible_header(
    rctx: &mut RenderCtx<'_, '_>,
    node: &UiNode,
    path: &str,
    open: bool,
) -> AnyElement {
    let UiNode::Collapsible {
        id,
        trailing,
        default_open,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    let palette = rctx.palette;
    let left = render_collapsible_left(node, open, palette);
    let toggle_id = id.clone();
    let default_val = *default_open;
    let mut header = h_flex()
        .id(SharedString::from(format!("coll-{id}-{path}")))
        .w_full()
        .items_center()
        .justify_between()
        .gap_2()
        .px_2p5()
        .py_1p5()
        .rounded_md()
        .cursor_pointer()
        .hover(move |s| s.bg(palette.hover))
        .child(left)
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            this.toggle_disclosure(&toggle_id, default_val, cx);
        }));
    if let Some(meta) = trailing.as_deref().filter(|t| !t.trim().is_empty()) {
        header = header.child(
            div()
                .text_xs()
                .font_family("monospace")
                .text_color(palette.muted)
                .flex_shrink_0()
                .child(meta.to_owned()),
        );
    }
    header.into_any_element()
}

fn render_collapsible_left(node: &UiNode, open: bool, palette: NachoPalette) -> AnyElement {
    let UiNode::Collapsible {
        title,
        subtitle,
        icon,
        tone,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    let chevron = if open {
        "chevron-down"
    } else {
        "chevron-right"
    };
    let mut left = h_flex().items_center().gap_2().min_w_0().child(
        Icon::empty()
            .path(format!("icons/{chevron}.svg"))
            .size(px(14.))
            .text_color(palette.muted),
    );
    if let Some(icon_name) = icon {
        left = left.child(
            Icon::empty()
                .path(format!("icons/{icon_name}.svg"))
                .size(px(14.))
                .text_color(tone_fg(*tone, palette)),
        );
    }
    left = left.child(
        div()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(tone_fg(*tone, palette))
            .truncate()
            .child(title.clone()),
    );
    if let Some(sub) = subtitle.as_deref().filter(|s| !s.trim().is_empty()) {
        left = left.child(
            div()
                .text_xs()
                .text_color(palette.muted)
                .truncate()
                .child(sub.to_owned()),
        );
    }
    left.into_any_element()
}

fn render_dropdown(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let UiNode::Dropdown { id, .. } = node else {
        return div().into_any_element();
    };
    let is_open = rctx.app.open_dropdown.as_deref() == Some(id.as_str());
    let trigger_bounds = Rc::new(Cell::new(Bounds::default()));
    let bounds_capture = Rc::clone(&trigger_bounds);
    let trigger = render_dropdown_trigger(rctx, node, path, is_open);
    let trigger_wrap = div()
        .on_children_prepainted(move |bounds, _, _| {
            if let Some(first) = bounds.first() {
                bounds_capture.set(*first);
            }
        })
        .child(trigger);

    v_flex()
        .relative()
        .child(trigger_wrap)
        .when(is_open, |container| {
            let menu = render_dropdown_menu(rctx, node, path, trigger_bounds);
            container.child(
                div().h(px(0.)).child(
                    deferred(
                        anchored()
                            .anchor(Anchor::TopLeft)
                            .offset(point(px(0.), px(4.)))
                            .snap_to_window_with_margin(px(8.))
                            .child(menu),
                    )
                    .with_priority(10),
                ),
            )
        })
        .into_any_element()
}

fn render_dropdown_trigger(
    rctx: &mut RenderCtx<'_, '_>,
    node: &UiNode,
    path: &str,
    is_open: bool,
) -> AnyElement {
    let UiNode::Dropdown {
        id,
        label,
        icon,
        variant,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    let palette = rctx.palette;
    let mut btn = Button::new(SharedString::from(format!("dd-trigger-{id}-{path}")))
        .compact()
        .with_size(Size::Small)
        .selected(is_open)
        .cursor_pointer()
        .label(label.clone())
        .child(
            Icon::empty()
                .path("icons/chevron-down.svg")
                .size(px(12.))
                .text_color(palette.muted),
        );
    if let Some(icon_name) = icon {
        btn = btn.icon(
            Icon::empty()
                .path(format!("icons/{icon_name}.svg"))
                .size(px(14.)),
        );
    }
    let dropdown_id = id.clone();
    apply_button_variant(btn, *variant)
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            if this.open_dropdown.as_deref() == Some(dropdown_id.as_str()) {
                this.open_dropdown = None;
            } else {
                this.open_dropdown = Some(dropdown_id.clone());
            }
            cx.notify();
        }))
        .into_any_element()
}

fn render_dropdown_menu(
    rctx: &mut RenderCtx<'_, '_>,
    node: &UiNode,
    path: &str,
    trigger_bounds: Rc<Cell<Bounds<Pixels>>>,
) -> AnyElement {
    let UiNode::Dropdown {
        id,
        menu_animation,
        items,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    let palette = rctx.palette;
    let rows: Vec<AnyElement> = items
        .iter()
        .enumerate()
        .map(|(idx, item)| render_dropdown_item(rctx, item, path, idx))
        .collect();
    let menu = v_flex()
        .id(SharedString::from(format!("dd-menu-{id}-{path}")))
        .occlude()
        .min_w(px(220.))
        .max_w(px(320.))
        .p_1p5()
        .gap_0p5()
        .rounded(px(12.))
        .bg(palette.panel)
        .border_1()
        .border_color(palette.border)
        .shadow_lg()
        .on_mouse_down_out(rctx.cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
            if !trigger_bounds.get().contains(&ev.position)
                && this.open_dropdown.take().is_some()
            {
                cx.notify();
            }
        }))
        .children(rows);
    apply_animation(
        menu,
        SharedString::from(format!("anim-dd-{id}-{path}")),
        menu_animation.as_ref(),
    )
}

fn render_dropdown_item(
    rctx: &mut RenderCtx<'_, '_>,
    item: &DropdownItem,
    path: &str,
    idx: usize,
) -> AnyElement {
    let palette = rctx.palette;
    let mut row = h_flex()
        .id(SharedString::from(format!("dd-item-{}-{path}-{idx}", item.id)))
        .w_full()
        .items_center()
        .gap_2()
        .px_2p5()
        .py_1p5()
        .rounded_lg();

    if let Some(icon_name) = item.icon.as_deref() {
        let icon_color = if item.active { palette.accent } else { palette.muted };
        row = row.child(
            Icon::empty()
                .path(format!("icons/{icon_name}.svg"))
                .size(px(14.))
                .text_color(icon_color),
        );
    }
    row = row.child(render_dropdown_item_text(item, palette));
    if let Some(badge) = item.badge.as_deref().filter(|b| !b.trim().is_empty()) {
        row = row.child(render_list_item_badge(badge, palette));
    }
    if item.active {
        row = row.child(
            Icon::empty()
                .path("icons/check.svg")
                .size(px(14.))
                .text_color(palette.accent),
        );
    }
    if item.disabled {
        return row.opacity(0.45).into_any_element();
    }
    let req = UiActionReq {
        surface_id: item.id.clone(),
        plugin_id: item.plugin_id.clone(),
        service: item.service.clone(),
        action_id: item.action_id.clone(),
        payload: item.payload.clone(),
    };
    row.cursor_pointer()
        .hover(move |s| s.bg(palette.hover))
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            this.open_dropdown = None;
            this.dispatch_ui_action(req.clone(), cx);
            cx.notify();
        }))
        .into_any_element()
}

fn render_dropdown_item_text(item: &DropdownItem, palette: NachoPalette) -> AnyElement {
    let mut col = v_flex().flex_1().min_w_0().gap_0p5().child(
        div()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette.text)
            .truncate()
            .child(item.label.clone()),
    );
    if let Some(sub) = item.subtitle.as_deref().filter(|s| !s.trim().is_empty()) {
        col = col.child(
            div()
                .text_xs()
                .text_color(palette.muted)
                .truncate()
                .child(sub.to_owned()),
        );
    }
    col.into_any_element()
}

fn render_text_input(rctx: &mut RenderCtx<'_, '_>, node: &UiNode) -> AnyElement {
    let UiNode::TextInput {
        field_id,
        placeholder,
        value,
        icon,
        shortcut_hint,
        masked,
        service,
        plugin_id,
        submit_action,
    } = node
    else {
        return div().into_any_element();
    };
    let spec = TextInputSpec {
        field_id,
        placeholder,
        initial_value: value,
        masked: *masked,
        service,
        plugin_id,
        submit_action: submit_action.as_deref(),
    };
    let state = rctx.app.ensure_text_input(&spec, rctx.window, rctx.cx);
    let palette = rctx.palette;

    let mut row = h_flex()
        .w_full()
        .items_center()
        .gap_2()
        .px_2p5()
        .py_1()
        .rounded(px(palette.radius))
        .bg(palette.card)
        .border_1()
        .border_color(palette.border);
    if let Some(icon_name) = icon {
        row = row.child(
            Icon::empty()
                .path(format!("icons/{icon_name}.svg"))
                .size(px(14.))
                .text_color(palette.muted),
        );
    }
    let mut input = Input::new(&state)
        .appearance(false)
        .bordered(false)
        .focus_ring(false)
        .with_size(Size::Small);
    if *masked {
        input = input.mask_toggle();
    }
    row = row.child(div().flex_1().min_w_0().child(input));
    if let Some(hint) = shortcut_hint.as_deref().filter(|h| !h.trim().is_empty()) {
        row = row.child(render_shortcut_badge(hint, palette));
    }
    row.into_any_element()
}

fn render_shortcut_badge(hint: &str, palette: NachoPalette) -> AnyElement {
    div()
        .px_1p5()
        .py_0p5()
        .rounded(px(4.))
        .bg(palette.panel)
        .border_1()
        .border_color(palette.border)
        .font_family("monospace")
        .text_xs()
        .text_color(palette.muted)
        .flex_shrink_0()
        .child(hint.to_owned())
        .into_any_element()
}

fn render_composer(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let UiNode::Composer {
        field_id,
        placeholder,
        service,
        plugin_id,
        action_id,
        bottom_left,
        bottom_right,
    } = node
    else {
        return div().into_any_element();
    };
    let spec = ComposerSpec {
        field_id,
        placeholder,
        service,
        plugin_id,
        action_id,
    };
    let state = rctx.app.ensure_composer(&spec, rctx.window, rctx.cx);
    let palette = rctx.palette;
    let left_nodes = render_children(rctx, bottom_left, path, "cl");
    let right_nodes = render_children(rctx, bottom_right, path, "cr");

    let mut box_el = v_flex()
        .w_full()
        .rounded(px(14.))
        .bg(palette.card)
        .border_1()
        .border_color(palette.border)
        .px_3()
        .pt_2p5()
        .pb_2()
        .gap_2()
        .child(Textarea::new(&state).appearance(false).bordered(false));

    if !left_nodes.is_empty() || !right_nodes.is_empty() {
        box_el = box_el.child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .child(h_flex().items_center().gap_1p5().children(left_nodes))
                .child(h_flex().items_center().gap_1p5().children(right_nodes)),
        );
    }
    box_el.into_any_element()
}
