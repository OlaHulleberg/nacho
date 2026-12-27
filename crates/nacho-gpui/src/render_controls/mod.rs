pub(crate) mod hold_menu;
mod buttons;
mod dropdown;
mod dropdown_detail;
mod dropdown_list;
mod inputs;

use gpui::{
    AnyElement, FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::switch::Switch;
use gpui_component::{Icon, Sizable as _, Size, h_flex, v_flex};
use nacho_contracts::ui::{UiActionReq, UiNode, UiTone};
use serde_json::{Value, json};

use crate::render_anim::Surface;
use crate::theme::NachoPalette;
use crate::ui_renderer::{RenderCtx, render_children, tone_badge_colors, tone_fg};

pub(crate) use self::buttons::{BUTTON_SIZE, connection_button, render_ui_icon};
use self::buttons::{hover_icon, render_action_button};
use self::dropdown::render_dropdown;
pub(crate) use self::dropdown::{dropdown_menu_shell, render_dropdown_anchor};
pub(crate) use self::dropdown_detail::DropdownCursor;
pub(crate) use self::dropdown_list::dropdown_on_open_req;
pub(crate) use self::inputs::render_text_input;

pub fn render_control_node(
    rctx: &mut RenderCtx<'_, '_>,
    node: &UiNode,
    path: &str,
) -> AnyElement {
    match node {
        UiNode::Dropdown { .. } => render_dropdown(rctx, node, path),
        UiNode::ActionButton { .. } => render_action_button(rctx, node, path),
        UiNode::ListItem { .. } => render_list_item(rctx, node, path),
        UiNode::ToggleSwitch { .. } => render_toggle_switch(rctx, node, path),
        UiNode::Collapsible { .. } => render_collapsible(rctx, node, path),
        UiNode::TextArea { field_id, placeholder, value } => {
            inputs::render_text_area(rctx, (field_id, placeholder, value))
        }
        UiNode::TextInput { .. } => render_text_input(rctx, node, None),
        UiNode::Composer { .. } => crate::render_composer::render_composer(rctx, node, path),
        UiNode::WindowControls if rctx.titlebar.inline() => h_flex()
            .children(
                rctx.titlebar
                    .controls(rctx.palette, rctx.window.is_maximized()),
            )
            .into_any_element(),
        _ => div().into_any_element(),
    }
}

fn list_item_shell(
    id: SharedString,
    group_id: SharedString,
    active: bool,
    fill: Hsla,
    palette: NachoPalette,
) -> gpui::Stateful<gpui::Div> {
    let hover_bg = if active { palette.hover } else { palette.card };
    h_flex()
        .id(id)
        .group(group_id)
        .w_full()
        .min_w_0()
        .min_h(px(36.))
        .overflow_hidden()
        .items_center()
        .gap_2()
        .px_2p5()
        .py_1p5()
        .rounded(px(8.))
        .cursor_pointer()
        .bg(fill)
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(palette.pressed))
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
    let group_id = SharedString::from(format!("list-grp-{id}-{path}"));
    let mut row = list_item_shell(
        SharedString::from(format!("list-item-{id}-{path}")),
        group_id.clone(),
        *active,
        crate::render_anim::preview::control_fill(
            format!("list-{id}-{path}"),
            if *active { palette.card } else { gpui::transparent_black() },
            rctx,
        ),
        palette,
    )
    .focusable()
    .tab_stop(true)
    .focus_visible(move |s| s.shadow(vec![palette.ring()]));
    if let Some(icon_name) = icon {
        let icon_color = if *active { palette.text } else { palette.muted };
        row = row.child(hover_icon(
            icon_name,
            14.,
            icon_color,
            palette.text,
            group_id,
        ));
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
        row = row.child(render_collapsible_trailing(trailing_text, palette));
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
        .flex_shrink_0()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(5.))
        .bg(bg)
        .text_size(px(11.))
        .line_height(px(14.))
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
    if !open && let Some(fold) = crate::render_anim::handoff::frame(rctx, id, children.len()) {
        let header = render_collapsible_header(rctx, node, path, fold.turn);
        return fold.render(header, children, path, rctx);
    }
    let collapsing = !open && !rctx.cx.reduce_motion() && rctx.app.is_disclosure_collapsing(id);
    let progress = crate::render_anim::reveal_progress(
        format!("disclosure-{id}-{path}"),
        Surface::Disclosure,
        open,
        rctx,
    );
    let header = render_collapsible_header(rctx, node, path, progress);
    let mut container = v_flex().w_full().gap_1().child(header);
    if (open || collapsing || progress > 0.0) && !children.is_empty() {
        let rendered = render_children(rctx, children, path, "d");
        let body = v_flex()
            .gap_1p5()
            .pl_4()
            .pt_1()
            .border_l_1()
            .border_color(palette.hairline_soft)
            .children(rendered);
        let animated = if rctx.virtual_row.is_some() {
            body.opacity(progress).into_any_element()
        } else {
            crate::render_anim::reveal_height(
                body.opacity(progress).into_any_element(),
                SharedString::from(format!("disclosure-h-{id}-{path}")),
                progress,
            )
        };
        container = container.child(animated);
    }
    container.into_any_element()
}

fn render_collapsible_header(
    rctx: &mut RenderCtx<'_, '_>,
    node: &UiNode,
    path: &str,
    progress: f32,
) -> AnyElement {
    let UiNode::Collapsible {
        id,
        icon,
        trailing,
        default_open,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    let palette = rctx.palette;
    let group_id = SharedString::from(format!("coll-grp-{id}-{path}"));
    let left = render_collapsible_left(node, progress, palette, group_id.clone());
    let toggle_id = id.clone();
    let default_val = *default_open;
    let mut header = h_flex()
        .id(SharedString::from(format!("coll-{id}-{path}")))
        .focusable()
        .tab_stop(true)
        .focus_visible(move |s| s.shadow(vec![palette.ring()]))
        .group(group_id)
        .w_full()
        .items_center()
        .justify_between()
        .gap_2()
        .px_2()
        .py_0p5()
        .rounded(px(6.))
        .cursor_pointer()
        .hover(move |s| s.bg(palette.hover))
        .active(move |s| s.bg(palette.pressed))
        .child(left)
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            this.toggle_disclosure(&toggle_id, default_val, cx);
        }));
    let label = icon.as_deref().and_then(crate::assets::icon_label);
    header = crate::render_timestamp::with_tooltip(header, rctx.hover_timestamp_ms, label, palette.muted);
    if let Some(meta) = trailing.as_deref().filter(|t| !t.trim().is_empty()) {
        header = header.child(render_collapsible_trailing(meta, palette));
    }
    header.into_any_element()
}

fn render_collapsible_trailing(meta: &str, palette: NachoPalette) -> AnyElement {
    if meta == "ok" {
        return Icon::empty()
            .path("icons/check.svg")
            .size(px(13.))
            .text_color(palette.active_fg)
            .flex_shrink_0()
            .into_any_element();
    }
    if meta == "failed" {
        return Icon::empty()
            .path("icons/x.svg")
            .size(px(13.))
            .text_color(palette.failed_fg)
            .flex_shrink_0()
            .into_any_element();
    }
    if let Some((add, del)) = parse_diff_trailing(meta) {
        return h_flex()
            .items_center()
            .gap_1p5()
            .flex_shrink_0()
            .text_xs()
            .font_family(crate::theme::ui_mono())
            .child(div().text_color(palette.active_fg).child(add.to_owned()))
            .child(div().text_color(palette.failed_fg).child(del.to_owned()))
            .into_any_element();
    }
    div()
        .text_xs()
        .font_family(crate::theme::ui_mono())
        .text_color(palette.muted)
        .flex_shrink_0()
        .child(meta.to_owned())
        .into_any_element()
}

fn parse_diff_trailing(meta: &str) -> Option<(&str, &str)> {
    let mut parts = meta.split_whitespace();
    let add = parts.next()?;
    let del = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let add_digits = add.strip_prefix('+')?;
    let del_digits = del.strip_prefix('-')?;
    if add_digits.is_empty()
        || del_digits.is_empty()
        || !add_digits.bytes().all(|b| b.is_ascii_digit())
        || !del_digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((add, del))
}

fn render_collapsible_left(
    node: &UiNode,
    progress: f32,
    palette: NachoPalette,
    group_id: SharedString,
) -> AnyElement {
    let UiNode::Collapsible {
        title,
        subtitle,
        trailing,
        icon,
        tone,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    let angle = gpui::radians(progress * std::f32::consts::FRAC_PI_2);
    let chevron = gpui::svg()
        .path("icons/chevron-right.svg")
        .size(px(14.))
        .text_color(palette.muted)
        .group_hover(group_id.clone(), move |s| s.text_color(palette.text))
        .with_transformation(gpui::Transformation::rotate(angle))
        .flex_shrink_0();
    let label = div()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(tone_fg(*tone, palette))
        .truncate()
        .child(title.clone());
    let mut left = h_flex().items_center().gap_2().min_w_0();
    if icon.is_none() && subtitle.is_none() && trailing.is_none() {
        return left.child(label).child(chevron).into_any_element();
    }
    left = left.child(chevron);
    if let Some(icon_name) = icon {
        let base_color = if *tone == UiTone::Default {
            palette.muted
        } else {
            tone_fg(*tone, palette)
        };
        let hover_color = if *tone == UiTone::Default {
            palette.text
        } else {
            base_color
        };
        left = left.child(hover_icon(
            icon_name,
            14.,
            base_color,
            hover_color,
            group_id,
        ));
    }
    left = left.child(label);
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
