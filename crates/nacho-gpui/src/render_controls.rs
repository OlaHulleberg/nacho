use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    Anchor, AnyElement, App, Bounds, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    MouseDownEvent, ParentElement as _, Pixels, SharedString, StatefulInteractiveElement as _,
    Styled as _, anchored, deferred, div, point, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Input, Textarea};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::switch::Switch;
use gpui_component::{FocusableExt as _, Icon, Sizable as _, Size, h_flex, v_flex};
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

struct ButtonStyle {
    bg: Hsla,
    hover_bg: Hsla,
    border: Option<Hsla>,
    fg: Hsla,
    icon_fg: Hsla,
    hover_fg: Hsla,
}

fn button_style(variant: ButtonVariant, palette: NachoPalette) -> ButtonStyle {
    match variant {
        ButtonVariant::Primary | ButtonVariant::CircleSend => ButtonStyle {
            bg: palette.accent,
            hover_bg: palette.accent_hover,
            border: None,
            fg: palette.accent_ink,
            icon_fg: palette.accent_ink,
            hover_fg: palette.accent_ink,
        },
        ButtonVariant::Secondary => ButtonStyle {
            bg: palette.card,
            hover_bg: palette.hover,
            border: Some(palette.border),
            fg: palette.text,
            icon_fg: palette.muted,
            hover_fg: palette.text,
        },
        ButtonVariant::Ghost | ButtonVariant::Icon => ButtonStyle {
            bg: gpui::transparent_black(),
            hover_bg: palette.hover,
            border: None,
            fg: palette.muted,
            icon_fg: palette.muted,
            hover_fg: palette.text,
        },
        ButtonVariant::Danger => ButtonStyle {
            bg: palette.failed_bg,
            hover_bg: Hsla {
                a: 0.24,
                ..palette.failed_fg
            },
            border: Some(Hsla {
                a: 0.32,
                ..palette.failed_fg
            }),
            fg: palette.failed_fg,
            icon_fg: palette.failed_fg,
            hover_fg: palette.failed_fg,
        },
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
    let variant = match tone {
        UiTone::Accent => ButtonVariant::Primary,
        UiTone::Danger => ButtonVariant::Danger,
        UiTone::Muted => ButtonVariant::Ghost,
        UiTone::Default | UiTone::Success | UiTone::Warning => ButtonVariant::Secondary,
    };
    let style = button_style(variant, rctx.palette);
    let mut el = h_flex()
        .id(SharedString::from(format!("ui-btn-{path}-{action_id}")))
        .h(px(28.))
        .px_2p5()
        .rounded(px(8.))
        .items_center()
        .justify_center()
        .bg(style.bg)
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(style.fg)
        .cursor_pointer()
        .hover(move |s| s.bg(style.hover_bg).text_color(style.hover_fg))
        .child(label.clone());
    if let Some(border) = style.border {
        el = el.border_1().border_color(border);
    }
    el.on_click(rctx.cx.listener(move |this, _, _, cx| {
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
    let style = button_style(*variant, rctx.palette);
    let icon_only = label.is_none();
    let mut el = styled_action_shell(
        SharedString::from(format!("act-{id}-{path}")),
        *variant,
        icon_only,
        &style,
    );
    if let Some(icon_name) = icon {
        el = el.child(action_button_icon(icon_name, style.icon_fg));
    }
    if let Some(text) = label {
        el = el.child(div().truncate().child(text.clone()));
    }
    if *disabled {
        return el.opacity(0.45).into_any_element();
    }
    let field_ids = field_ids.clone();
    el.cursor_pointer()
        .hover(move |s| s.bg(style.hover_bg).text_color(style.hover_fg))
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            let mut req = base_req.clone();
            if !field_ids.is_empty() {
                req.payload = inject_fields(this, &req.payload, &field_ids, cx);
            }
            this.dispatch_ui_action(req, cx);
        }))
        .into_any_element()
}

fn action_button_icon(name: &str, color: Hsla) -> AnyElement {
    Icon::empty()
        .path(format!("icons/{name}.svg"))
        .size(px(14.))
        .text_color(color)
        .flex_shrink_0()
        .into_any_element()
}

fn styled_action_shell(
    id: SharedString,
    variant: ButtonVariant,
    icon_only: bool,
    style: &ButtonStyle,
) -> gpui::Stateful<gpui::Div> {
    let mut el = h_flex()
        .id(id)
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .gap_1p5()
        .bg(style.bg)
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(style.fg);
    el = if icon_only {
        el.size(px(28.)).rounded(px(7.))
    } else if matches!(variant, ButtonVariant::Ghost | ButtonVariant::Icon) {
        el.h(px(28.)).px_2().rounded(px(7.))
    } else {
        el.h(px(30.)).px_2p5().rounded(px(8.))
    };
    if let Some(border) = style.border {
        el = el.border_1().border_color(border);
    }
    el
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
        .size(px(30.))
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
        .min_w_0()
        .overflow_hidden()
        .items_center()
        .gap_2()
        .px_2()
        .py_1p5()
        .rounded(px(7.))
        .cursor_pointer()
        .bg(if *active {
            palette.hover
        } else {
            gpui::transparent_black()
        })
        .hover(move |s| s.bg(palette.hover));

    if let Some(icon_name) = icon {
        let icon_color = if *active { palette.text } else { palette.muted };
        row = row.child(
            Icon::empty()
                .path(format!("icons/{icon_name}.svg"))
                .size(px(14.))
                .text_color(icon_color)
                .flex_shrink_0(),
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
        .rounded(px(5.))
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
        .px_2()
        .py_1()
        .rounded(px(6.))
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

const DROPDOWN_SEARCH_THRESHOLD: usize = 8;
const DROPDOWN_VISIBLE_LIMIT: usize = 100;

fn render_dropdown(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let UiNode::Dropdown { id, items, .. } = node else {
        return div().into_any_element();
    };
    let searchable = items.len() > DROPDOWN_SEARCH_THRESHOLD;
    let is_open = rctx.app.open_dropdown.as_deref() == Some(id.as_str());
    let trigger_bounds = Rc::new(Cell::new(Bounds::default()));
    let bounds_capture = Rc::clone(&trigger_bounds);
    let trigger = render_dropdown_trigger(rctx, node, path, is_open, searchable);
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
            let menu = render_dropdown_menu(rctx, node, path, trigger_bounds, searchable);
            container.child(
                div().h(px(0.)).child(
                    deferred(
                        anchored()
                            .anchor(Anchor::TopLeft)
                            .offset(point(px(0.), px(6.)))
                            .snap_to_window_with_margin(px(10.))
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
    searchable: bool,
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
    let is_secondary = matches!(variant, ButtonVariant::Secondary);
    let trigger = style_dropdown_trigger(
        h_flex().id(SharedString::from(format!("dd-trigger-{id}-{path}"))),
        is_secondary,
        is_open,
        palette,
    );
    let left = render_dropdown_trigger_left(label, icon.as_deref(), is_secondary, palette);
    let dropdown_id = id.clone();
    trigger
        .child(left)
        .child(
            Icon::empty()
                .path("icons/chevron-down.svg")
                .size(px(12.))
                .text_color(palette.muted)
                .flex_shrink_0(),
        )
        .on_click(rctx.cx.listener(move |this, _, window, cx| {
            this.toggle_dropdown(dropdown_id.clone(), searchable, window, cx);
        }))
        .into_any_element()
}

fn style_dropdown_trigger(
    base: gpui::Stateful<gpui::Div>,
    is_secondary: bool,
    is_open: bool,
    palette: NachoPalette,
) -> gpui::Stateful<gpui::Div> {
    let trigger = base
        .min_w_0()
        .max_w_full()
        .overflow_hidden()
        .items_center()
        .justify_between()
        .gap_2()
        .rounded(px(8.))
        .cursor_pointer()
        .hover(move |s| s.bg(palette.hover));
    if is_secondary {
        trigger
            .w_full()
            .px_3()
            .py_2()
            .bg(if is_open { palette.hover } else { palette.card })
            .border_1()
            .border_color(if is_open { palette.accent } else { palette.border })
    } else {
        trigger
            .max_w(px(260.))
            .px_2()
            .py_1()
            .bg(if is_open {
                palette.hover
            } else {
                gpui::transparent_black()
            })
    }
}

fn render_dropdown_trigger_left(
    label: &str,
    icon: Option<&str>,
    is_secondary: bool,
    palette: NachoPalette,
) -> AnyElement {
    let mut left = h_flex().items_center().gap_1p5().min_w_0();
    if let Some(icon_name) = icon {
        left = left.child(
            Icon::empty()
                .path(format!("icons/{icon_name}.svg"))
                .size(px(13.))
                .text_color(if is_secondary { palette.accent } else { palette.muted })
                .flex_shrink_0(),
        );
    }
    left.child(
        div()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette.text)
            .truncate()
            .child(label.to_owned()),
    )
    .into_any_element()
}

fn render_dropdown_menu(
    rctx: &mut RenderCtx<'_, '_>,
    node: &UiNode,
    path: &str,
    trigger_bounds: Rc<Cell<Bounds<Pixels>>>,
    searchable: bool,
) -> AnyElement {
    let UiNode::Dropdown {
        id,
        variant,
        menu_animation,
        items,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    let palette = rctx.palette;
    let query = rctx.app.dropdown_query(id, rctx.cx);
    let filtered = filter_dropdown_items(items, &query);
    let total_matched = filtered.len();
    let list_el = render_dropdown_list(rctx, id, path, &filtered);
    let mut menu = v_flex()
        .id(SharedString::from(format!("dd-menu-{id}-{path}")))
        .occlude()
        .rounded(px(12.))
        .bg(palette.panel)
        .border_1()
        .border_color(palette.border)
        .shadow_lg()
        .overflow_hidden()
        .on_mouse_down_out(rctx.cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
            if !trigger_bounds.get().contains(&ev.position) {
                this.close_dropdown(cx);
            }
        }));
    menu = if searchable {
        let width = if matches!(variant, ButtonVariant::Secondary) {
            px(440.)
        } else {
            px(360.)
        };
        menu.w(width)
    } else {
        menu.min_w(px(230.)).max_w(px(320.))
    };
    if searchable && let Some(search_entity) = rctx.app.dropdown_search_entity(id) {
        menu = menu.child(render_dropdown_search(search_entity, total_matched, palette));
    }
    menu = menu.child(list_el);
    apply_animation(
        menu,
        SharedString::from(format!("anim-dd-{id}-{path}")),
        menu_animation.as_ref(),
    )
}

fn render_dropdown_search(
    state: gpui::Entity<gpui_component::input::InputState>,
    matched: usize,
    palette: NachoPalette,
) -> AnyElement {
    h_flex()
        .w_full()
        .items_center()
        .gap_2()
        .px_2p5()
        .py_1p5()
        .border_b_1()
        .border_color(palette.border)
        .bg(palette.panel)
        .child(
            Icon::empty()
                .path("icons/search.svg")
                .size(px(13.))
                .text_color(palette.muted)
                .flex_shrink_0(),
        )
        .child(
            div().flex_1().min_w_0().child(
                Input::new(&state)
                    .appearance(false)
                    .bordered(false)
                    .focus_ring(false)
                    .with_size(Size::Small),
            ),
        )
        .child(
            div()
                .text_xs()
                .font_family("monospace")
                .text_color(palette.muted)
                .flex_shrink_0()
                .child(matched.to_string()),
        )
        .into_any_element()
}

fn render_dropdown_list(
    rctx: &mut RenderCtx<'_, '_>,
    id: &str,
    path: &str,
    filtered: &[&DropdownItem],
) -> AnyElement {
    let palette = rctx.palette;
    if filtered.is_empty() {
        return div()
            .px_3()
            .py_4()
            .text_xs()
            .text_color(palette.muted)
            .child("No matches found")
            .into_any_element();
    }
    let mut rows: Vec<AnyElement> = filtered
        .iter()
        .take(DROPDOWN_VISIBLE_LIMIT)
        .enumerate()
        .map(|(idx, item)| render_dropdown_item(rctx, item, path, idx))
        .collect();
    if filtered.len() > DROPDOWN_VISIBLE_LIMIT {
        let remaining = filtered.len() - DROPDOWN_VISIBLE_LIMIT;
        rows.push(
            div()
                .px_2p5()
                .py_1p5()
                .text_xs()
                .text_color(palette.muted)
                .child(format!("Type to filter {remaining} more..."))
                .into_any_element(),
        );
    }
    if filtered.len() <= DROPDOWN_SEARCH_THRESHOLD {
        return v_flex()
            .w_full()
            .p_1p5()
            .gap_0p5()
            .children(rows)
            .into_any_element();
    }
    div()
        .w_full()
        .h(px(288.))
        .child(
            v_flex()
                .w_full()
                .p_1p5()
                .gap_0p5()
                .overflow_y_scrollbar()
                .id(SharedString::from(format!("dd-scroll-{id}-{path}")))
                .children(rows),
        )
        .into_any_element()
}

fn filter_dropdown_items<'a>(items: &'a [DropdownItem], query: &str) -> Vec<&'a DropdownItem> {
    if query.is_empty() {
        return items.iter().collect();
    }
    let tokens: Vec<&str> = query.split_whitespace().collect();
    items
        .iter()
        .filter(|item| {
            let label = item.label.to_ascii_lowercase();
            let sub = item
                .subtitle
                .as_deref()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let badge = item
                .badge
                .as_deref()
                .unwrap_or_default()
                .to_ascii_lowercase();
            tokens
                .iter()
                .all(|tok| label.contains(tok) || sub.contains(tok) || badge.contains(tok))
        })
        .collect()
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
        .min_w_0()
        .items_center()
        .gap_2()
        .px_2p5()
        .py_1p5()
        .rounded(px(7.))
        .bg(if item.active {
            palette.hover
        } else {
            gpui::transparent_black()
        });
    if let Some(icon_name) = item.icon.as_deref() {
        let color = if item.active { palette.accent } else { palette.muted };
        row = row.child(
            Icon::empty()
                .path(format!("icons/{icon_name}.svg"))
                .size(px(13.))
                .text_color(color)
                .flex_shrink_0(),
        );
    }
    row = append_dropdown_item_meta(row.child(render_dropdown_item_text(item, palette)), item, palette);
    if item.disabled {
        return row.opacity(0.45).into_any_element();
    }
    let req = dropdown_item_req(item);
    row.cursor_pointer()
        .hover(move |s| s.bg(palette.hover))
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            this.close_dropdown(cx);
            this.dispatch_ui_action(req.clone(), cx);
        }))
        .into_any_element()
}

fn append_dropdown_item_meta(
    mut row: gpui::Stateful<gpui::Div>,
    item: &DropdownItem,
    palette: NachoPalette,
) -> gpui::Stateful<gpui::Div> {
    if let Some(badge) = item.badge.as_deref().filter(|b| !b.trim().is_empty()) {
        row = row.child(
            div()
                .text_xs()
                .font_family("monospace")
                .text_color(palette.muted)
                .flex_shrink_0()
                .child(badge.to_owned()),
        );
    }
    if item.active {
        row = row.child(
            Icon::empty()
                .path("icons/check.svg")
                .size(px(13.))
                .text_color(palette.accent)
                .flex_shrink_0(),
        );
    }
    row
}

fn dropdown_item_req(item: &DropdownItem) -> UiActionReq {
    UiActionReq {
        surface_id: item.id.clone(),
        plugin_id: item.plugin_id.clone(),
        service: item.service.clone(),
        action_id: item.action_id.clone(),
        payload: item.payload.clone(),
    }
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
        .min_w_0()
        .overflow_hidden()
        .items_center()
        .gap_2()
        .px_2p5()
        .py_1p5()
        .rounded(px(8.))
        .bg(palette.code_bg)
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
        .rounded(px(16.))
        .bg(palette.card)
        .border_1()
        .border_color(palette.border)
        .px_4()
        .pt_3p5()
        .pb_2p5()
        .gap_3()
        .child(
            div()
                .w_full()
                .min_h(px(56.))
                .child(Textarea::new(&state).appearance(false).bordered(false)),
        );

    if !left_nodes.is_empty() || !right_nodes.is_empty() {
        box_el = box_el.child(render_composer_footer(left_nodes, right_nodes));
    }
    box_el.into_any_element()
}

fn render_composer_footer(
    left_nodes: Vec<AnyElement>,
    right_nodes: Vec<AnyElement>,
) -> AnyElement {
    h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .justify_between()
        .gap_2()
        .child(h_flex().min_w_0().items_center().gap_1().children(left_nodes))
        .child(
            h_flex()
                .min_w_0()
                .flex_shrink_0()
                .items_center()
                .gap_1p5()
                .children(right_nodes),
        )
        .into_any_element()
}
