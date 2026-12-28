use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    Anchor, AnyElement, Bounds, FontWeight, InteractiveElement as _, IntoElement, MouseButton,
    MouseDownEvent, ParentElement as _, Pixels, SharedString, StatefulInteractiveElement as _,
    Styled as _, anchored, deferred, div, img, point, prelude::FluentBuilder as _, px,
};
use gpui_component::{Icon, h_flex, v_flex};
use nacho_contracts::ui::{
    ButtonVariant, DropdownAction, DropdownItem, DropdownSegmentOption, DropdownSegmentPicker,
    DropdownSidePanel, DropdownTriggerStyle, MenuPlacement, UiActionReq, UiNode, UiTone,
};

use crate::app::{DropdownOpenOpts, NachoApp};
use crate::layers::dropdown_priority;
use crate::render_anim::{ButtonPress, Surface, reveal};
use crate::render_layout::responsive::Viewport;
use crate::theme::NachoPalette;
use crate::ui_renderer::{RenderCtx, tone_dot_color};

use super::buttons::{BUTTON_SIZE, ButtonStyle, hover_icon, hover_icon_path, render_ui_icon, styled_action_shell};
use super::dropdown_list::{
    DropdownMainCol, DropdownRailData, apply_dropdown_menu_width, collect_dropdown_groups,
    dropdown_item_colors, dropdown_item_req, dropdown_menu_width, filter_dropdown_items,
    render_dropdown_group_rail, render_dropdown_main_col, split_footer_items,
};

pub(super) const DROPDOWN_SEARCH_THRESHOLD: usize = 8;
pub(super) const DROPDOWN_VISIBLE_LIMIT: usize = 100;

pub(super) fn render_dropdown(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let UiNode::Dropdown {
        id,
        label,
        items,
        search_placeholder,
        placement,
        trigger_style,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    let full_width_profile =
        matches!(trigger_style, DropdownTriggerStyle::Profile) && !label.trim().is_empty();
    let searchable = search_placeholder.is_some()
        || items.len() > DROPDOWN_SEARCH_THRESHOLD
        || items.iter().any(|item| item.pin.is_some());
    let is_open = rctx.app.dropdown.id.as_deref() == Some(id.as_str());
    let closing = !rctx.cx.reduce_motion() && rctx.app.dropdown.closing.as_ref() == Some(id);
    rctx.app.dropdown.mounted |= is_open || closing;
    let trigger_bounds = rctx
        .window
        .use_keyed_state(
            SharedString::from(format!("dd-trigger-bounds-{id}-{path}")),
            rctx.cx,
            |_, _| Rc::new(Cell::new(Bounds::<Pixels>::default())),
        )
        .read(rctx.cx)
        .clone();
    let bounds_capture = Rc::clone(&trigger_bounds);
    let trigger = render_dropdown_trigger(rctx, node, path, is_open, searchable);
    let trigger_wrap = div()
        .flex()
        .min_w_0()
        .max_w_full()
        .when(full_width_profile, |el| el.w_full())
        .on_children_prepainted(move |bounds, _, _| {
            if let Some(first) = bounds.first() {
                bounds_capture.set(*first);
            }
        })
        .child(trigger);

    let opens_up = matches!(placement, MenuPlacement::Top);
    let popup = (is_open || closing).then(|| {
        let menu = render_dropdown_menu(rctx, node, path, trigger_bounds, searchable);
        render_dropdown_anchor(menu, opens_up, rctx.viewport(), dropdown_priority(rctx.layer_base))
    });
    let mut container = v_flex()
        .min_w(px(if rctx.viewport().tight() { 40. } else { 0. }))
        .max_w_full()
        .relative()
        .when(full_width_profile, |el| el.w_full());
    if opens_up && let Some(el) = popup {
        container = container.child(el).child(trigger_wrap);
    } else if let Some(el) = popup {
        container = container.child(trigger_wrap).child(el);
    } else {
        container = container.child(trigger_wrap);
    }
    container.into_any_element()
}

pub(crate) fn render_dropdown_anchor(
    menu: AnyElement,
    opens_up: bool,
    viewport: Viewport,
    priority: usize,
) -> AnyElement {
    let anchor = if opens_up {
        Anchor::BottomLeft
    } else {
        Anchor::TopLeft
    };
    let dy = if opens_up { px(-6.) } else { px(6.) };
    let popup = match viewport.popup_origin() {
        Some(origin) => anchored().anchor(Anchor::TopCenter).position(origin),
        None => anchored().anchor(anchor).offset(point(px(0.), dy)),
    };
    div()
        .h(px(0.))
        .child(
            deferred(
                popup
                    .snap_to_window_with_margin(viewport.popup_margin())
                    .child(menu),
            )
            .with_priority(priority),
        )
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
        subtitle,
        search_placeholder,
        icon,
        avatar,
        status_tone,
        variant,
        trigger_style,
        items,
        on_open_action,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    let opts = DropdownOpenOpts {
        has_detail: items.iter().any(|item| item.detail.is_some()),
        search: searchable.then(|| {
            search_placeholder
                .clone()
                .unwrap_or_else(|| "Search…".into())
        }),
        on_open_action: on_open_action.clone(),
    };
    if matches!(trigger_style, DropdownTriggerStyle::Profile) {
        return render_profile_trigger(
            rctx,
            ProfileTriggerData {
                id,
                path,
                label,
                subtitle: subtitle.as_deref(),
                avatar: avatar.as_deref(),
                status_tone: *status_tone,
                is_open,
                open_opts: opts,
            },
        );
    }
    render_standard_trigger(
        rctx,
        StandardTriggerData {
            id,
            path,
            label,
            subtitle: subtitle.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            icon: icon.as_deref(),
            variant: *variant,
            tight: rctx.viewport().tight(),
            is_open,
            open_opts: opts,
        },
    )
}

struct StandardTriggerData<'a> {
    id: &'a str,
    path: &'a str,
    label: &'a str,
    subtitle: Option<&'a str>,
    icon: Option<&'a str>,
    variant: ButtonVariant,
    tight: bool,
    is_open: bool,
    open_opts: DropdownOpenOpts,
}

fn render_standard_trigger(
    rctx: &mut RenderCtx<'_, '_>,
    data: StandardTriggerData<'_>,
) -> AnyElement {
    let palette = rctx.palette;
    let (id, path, is_open) = (data.id, data.path, data.is_open);
    let trigger_id = SharedString::from(format!("dd-trigger-{id}-{path}"));
    let variant = match data.variant {
        ButtonVariant::Icon if data.icon.is_some() && rctx.viewport().single_pane() => {
            ButtonVariant::Icon
        }
        ButtonVariant::SplitMenu | ButtonVariant::Secondary => data.variant,
        _ => ButtonVariant::Ghost,
    };
    let style = ButtonStyle::new(variant, palette);
    let press = ButtonPress::new(trigger_id.clone(), rctx.window, rctx.cx);
    let scale = press.scale;
    let trigger = if variant == ButtonVariant::Icon
        && let Some(icon) = data.icon
    {
        styled_action_shell(trigger_id, variant, true, style, scale)
            .size(px(40.))
            .child(render_ui_icon(icon, 18. * scale, palette.muted))
    } else if variant == ButtonVariant::SplitMenu {
        styled_action_shell(trigger_id, variant, true, style, scale).child(render_ui_icon(
            "chevron-down",
            14. * scale,
            style.fg,
        ))
    } else {
        render_labeled_trigger(trigger_id, &data, palette, scale)
    };
    let dropdown_id = id.to_owned();
    let opts = data.open_opts;
    let full = match data.subtitle {
        Some(subtitle) => format!("{} {subtitle}", data.label),
        None => data.label.to_owned(),
    };
    let trigger = if is_open || press.held {
        trigger.bg(style.pressed_bg)
    } else {
        trigger.bg(style.bg).hover(move |s| s.bg(style.hover_bg))
    };
    style
        .interactive(trigger, press)
        .when(variant == ButtonVariant::Secondary, |el| el.w_full())
        .role(gpui::Role::Button)
        .aria_expanded(is_open)
        .aria_label(full.clone())
        .text_color(if is_open { palette.text } else { palette.muted })
        .hover(move |s| s.text_color(palette.text))
        .focus_visible(move |s| s.text_color(palette.text))
        .tooltip(move |window, cx| {
            gpui_component::tooltip::Tooltip::new(full.clone()).build(window, cx)
        })
        .on_mouse_down(MouseButton::Left, |_, window, _| {
            window.prevent_default();
        })
        .on_click(rctx.cx.listener(move |this, _, window, cx| {
            this.toggle_dropdown(dropdown_id.clone(), opts.clone(), window, cx);
        }))
        .into_any_element()
}

struct ProfileTriggerData<'a> {
    id: &'a str,
    path: &'a str,
    label: &'a str,
    subtitle: Option<&'a str>,
    avatar: Option<&'a str>,
    status_tone: Option<UiTone>,
    is_open: bool,
    open_opts: DropdownOpenOpts,
}

fn profile_trigger_shell(
    id: SharedString,
    group_id: SharedString,
    is_open: bool,
    palette: NachoPalette,
) -> gpui::Stateful<gpui::Div> {
    h_flex()
        .id(id)
        .group(group_id)
        .w_full()
        .min_w_0()
        .items_center()
        .gap_2p5()
        .px_2()
        .py_1p5()
        .rounded(px(9.))
        .cursor_pointer()
        .bg(if is_open {
            palette.hover
        } else {
            gpui::transparent_black()
        })
        .hover(move |s| s.bg(palette.hover))
        .active(move |s| s.bg(palette.pressed))
}

fn render_profile_trigger(rctx: &mut RenderCtx<'_, '_>, data: ProfileTriggerData<'_>) -> AnyElement {
    let palette = rctx.palette;
    let dropdown_id = data.id.to_owned();
    let open_opts = data.open_opts;
    let avatar = render_profile_avatar(rctx, data.avatar.is_some(), data.status_tone);
    let elem_id = SharedString::from(format!("dd-profile-{}-{}", data.id, data.path));
    if data.label.trim().is_empty() {
        return h_flex()
            .id(elem_id)
            .focusable()
            .tab_stop(true)
            .focus_visible(move |s| s.shadow(vec![palette.ring()]))
            .size(px(34.))
            .rounded(px(9.))
            .items_center()
            .justify_center()
            .cursor_pointer()
            .bg(if data.is_open {
                palette.hover
            } else {
                gpui::transparent_black()
            })
            .hover(move |s| s.bg(palette.hover))
            .active(move |s| s.bg(palette.pressed))
            .child(avatar)
            .on_click(rctx.cx.listener(move |this, _, window, cx| {
                this.toggle_dropdown(dropdown_id.clone(), open_opts.clone(), window, cx);
            }))
            .into_any_element();
    }
    let group_id = SharedString::from(format!("dd-prof-grp-{}-{}", data.id, data.path));
    let text = render_profile_text(data.label, data.subtitle, data.status_tone, palette);
    let chevrons = hover_icon_path(
        "icons/chevrons-up-down.svg",
        13.,
        palette.muted,
        palette.text,
        group_id.clone(),
    );
    profile_trigger_shell(elem_id, group_id, data.is_open, palette)
        .focusable()
        .tab_stop(true)
        .focus_visible(move |s| s.shadow(vec![palette.ring()]))
        .child(avatar)
        .child(text)
        .child(chevrons)
        .on_click(rctx.cx.listener(move |this, _, window, cx| {
            this.toggle_dropdown(dropdown_id.clone(), open_opts.clone(), window, cx);
        }))
        .into_any_element()
}

fn render_profile_avatar(
    rctx: &RenderCtx<'_, '_>,
    has_avatar: bool,
    _status_tone: Option<UiTone>,
) -> AnyElement {
    let palette = rctx.palette;
    let inner = if has_avatar {
        img(rctx.app.logo_image.clone())
            .size(px(22.))
            .rounded(px(5.))
            .into_any_element()
    } else {
        Icon::empty()
            .path("icons/user.svg")
            .size(px(14.))
            .text_color(palette.text)
            .into_any_element()
    };
    div()
        .size(px(28.))
        .rounded(px(7.))
        .bg(palette.card)
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .child(inner)
        .into_any_element()
}

fn render_profile_text(
    label: &str,
    subtitle: Option<&str>,
    status_tone: Option<UiTone>,
    palette: NachoPalette,
) -> AnyElement {
    let mut col = v_flex().flex_1().min_w_0().gap_0p5().child(
        div()
            .text_size(px(12.))
            .line_height(px(15.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette.text)
            .truncate()
            .child(label.to_owned()),
    );
    if let Some(sub) = subtitle.filter(|s| !s.trim().is_empty()) {
        let mut sub_row = h_flex().items_center().gap_1p5().min_w_0();
        if let Some(tone) = status_tone {
            sub_row = sub_row.child(
                div()
                    .size(px(5.))
                    .rounded(px(99.))
                    .flex_shrink_0()
                    .bg(tone_dot_color(tone, palette)),
            );
        }
        sub_row = sub_row.child(
            div()
                .text_size(px(11.))
                .line_height(px(14.))
                .text_color(palette.muted)
                .truncate()
                .child(sub.to_owned()),
        );
        col = col.child(sub_row);
    }
    col.into_any_element()
}

fn render_labeled_trigger(
    trigger_id: SharedString,
    data: &StandardTriggerData<'_>,
    palette: NachoPalette,
    scale: f32,
) -> gpui::Stateful<gpui::Div> {
    let is_secondary = data.variant == ButtonVariant::Secondary;
    let group_id = SharedString::from(format!("dd-trig-grp-{}-{}", data.id, data.path));
    let left = render_dropdown_trigger_left(data, is_secondary, palette, group_id.clone(), scale);
    let chevron = hover_icon_path(
        "icons/chevron-down.svg",
        12. * scale,
        palette.muted,
        palette.text,
        group_id.clone(),
    );
    let padding = match (is_secondary, data.tight) {
        (true, _) => 12.,
        (false, true) => 4.,
        _ => 8.,
    };
    let trigger = h_flex()
        .id(trigger_id)
        .group(group_id)
        .min_w_0()
        .max_w_full()
        .h(px(if data.tight { 36. } else { BUTTON_SIZE }))
        .px(px((padding * scale).floor()))
        .overflow_hidden()
        .items_center()
        .justify_between()
        .gap(px(if data.tight { 3. } else { 8. * scale }))
        .rounded(px(8.))
        .child(left)
        .child(chevron);
    if is_secondary {
        trigger.w_full()
    } else {
        trigger.max_w(px(260.))
    }
}

fn render_dropdown_trigger_left(
    data: &StandardTriggerData<'_>,
    is_secondary: bool,
    palette: NachoPalette,
    group_id: SharedString,
    scale: f32,
) -> AnyElement {
    let mut left = h_flex()
        .items_center()
        .gap(px(4. * scale))
        .min_w_0()
        .overflow_hidden()
        .text_size(px(13. * scale))
        .line_height(px(18.))
        .font_weight(FontWeight::MEDIUM);
    if let Some(icon_name) = data.icon {
        let base_color = if is_secondary {
            palette.accent
        } else {
            palette.muted
        };
        let hover_color = if is_secondary {
            palette.accent
        } else {
            palette.text
        };
        left = left.child(hover_icon(
            icon_name,
            13. * scale,
            base_color,
            hover_color,
            group_id,
        ));
    }
    left.child(
        div()
            .min_w_0()
            .text_color(palette.text)
            .truncate()
            .child(data.label.to_owned()),
    )
    .when_some(
        data.subtitle.filter(|_| !data.tight || is_secondary),
        |left, subtitle| {
            left.child(
                div()
                    .flex_shrink_0()
                    .max_w(px(96. * scale))
                    .truncate()
                    .child(subtitle.to_owned()),
            )
        },
    )
    .into_any_element()
}

struct DropdownMenuSpec<'a> {
    id: &'a str,
    path: &'a str,
    items: &'a [DropdownItem],
    side_panel: Option<&'a DropdownSidePanel>,
    header_action: Option<&'a DropdownAction>,
    rail_actions: &'a [DropdownAction],
    searchable: bool,
    above: bool,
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
        placement,
        items,
        side_panel,
        header_action,
        rail_actions,
        ..
    } = node
    else {
        return div().into_any_element();
    };
    let palette = rctx.palette;
    let trigger_width = f32::from(trigger_bounds.get().size.width);
    let has_side = side_panel.as_ref().is_some_and(side_panel_visible);
    let (content, has_rail) = render_dropdown_menu_body(
        rctx,
        DropdownMenuSpec {
            id,
            path,
            items,
            above: matches!(placement, MenuPlacement::Top) && !rctx.viewport().stack_menu(),
            side_panel: side_panel.as_ref().filter(|panel| side_panel_visible(panel)),
            header_action: header_action.as_ref(),
            rail_actions,
            searchable,
        },
    );
    let width = dropdown_menu_width(*variant, searchable, has_rail, has_side, trigger_width);
    let menu = dropdown_menu_shell(
        SharedString::from(format!("dd-menu-{id}-{path}")),
        palette,
        width.or_else(|| rctx.viewport().tight().then_some(340.)),
    )
    .on_mouse_down_out(rctx.cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
        if !matches!(ev.button, MouseButton::Navigate(_))
            && !trigger_bounds.get().contains(&ev.position)
        {
            this.close_dropdown(cx);
        }
    }));
    let menu = menu_content(menu, content, rctx.viewport());
    let open = rctx.app.dropdown.id.is_some();
    let menu = menu.when(!open, |menu| {
        menu.relative().child(div().absolute().inset_0().occlude())
    });
    reveal(menu, format!("menu-{id}-{path}"), Surface::Menu, open, rctx)
}

pub(super) fn compact_menu(viewport: Viewport) -> bool {
    viewport.single_pane() || viewport.short()
}

pub(super) fn popup_target(viewport: Viewport, base: f32) -> Pixels {
    px(if compact_menu(viewport) {
        base.max(40.)
    } else {
        base
    })
}

fn menu_content(
    menu: gpui::Stateful<gpui::Div>,
    content: AnyElement,
    viewport: Viewport,
) -> gpui::Stateful<gpui::Div> {
    if !compact_menu(viewport) {
        return menu.child(content);
    }
    menu.min_w(px(viewport
        .popup_width()
        .min(super::dropdown_list::DROPDOWN_MENU_MIN_WIDTH)))
        .max_w(px(viewport.popup_width()))
        .max_h(px((viewport.height - 20.).max(1.)))
        .overflow_y_scroll()
        .child(div().flex_shrink_0().w_full().child(content))
}

pub(crate) fn dropdown_menu_shell(
    id: SharedString,
    palette: NachoPalette,
    width: Option<f32>,
) -> gpui::Stateful<gpui::Div> {
    apply_dropdown_menu_width(
        v_flex()
            .id(id)
            .occlude()
            .rounded(px(15.))
            .bg(palette.card)
            .border_1()
            .border_color(palette.floating_edge)
            .shadow_lg()
            .overflow_hidden(),
        width,
    )
}

fn render_dropdown_menu_body(
    rctx: &mut RenderCtx<'_, '_>,
    spec: DropdownMenuSpec<'_>,
) -> (AnyElement, bool) {
    let groups = collect_dropdown_groups(spec.items);
    let has_rail = spec.searchable && !groups.is_empty();
    let (body_items, footer_items) = split_footer_items(spec.items, has_rail);
    let selected_group = resolve_dropdown_group(rctx.app, spec.id, &groups);
    let query = rctx.app.dropdown_query(spec.id, rctx.cx);
    let filtered = filter_dropdown_items(&body_items, &query, selected_group.as_deref());
    let index = rctx.app.dropdown.cursor.resolve(&filtered);
    let main_col = render_dropdown_main_col(
        rctx,
        DropdownMainCol {
            id: spec.id,
            path: spec.path,
            filtered: &filtered,
            stacked: spec.side_panel.is_some() && rctx.viewport().stack_menu(),
            footer_items: &footer_items,
            header_action: spec.header_action,
            fallback_actions: if has_rail { &[] } else { spec.rail_actions },
            empty_hint: "No matches found",
        },
    );
    if !has_rail && spec.side_panel.is_none() {
        let body =
            super::dropdown_detail::with_detail(rctx, main_col, &filtered, index, spec.above);
        return (body, false);
    }
    let mut split = h_flex().w_full().items_stretch();
    if has_rail {
        split = split.child(render_dropdown_group_rail(
            rctx,
            DropdownRailData {
                id: spec.id,
                path: spec.path,
                groups: &groups,
                selected: selected_group.as_deref(),
                rail_actions: spec.rail_actions,
            },
        ));
    }
    split = split.child(main_col);
    if let Some(panel) = spec.side_panel {
        let stacked = rctx.viewport().stack_menu();
        let side = render_dropdown_side_panel(rctx, panel, spec.path);
        split = if stacked {
            v_flex().w_full().child(split).child(side)
        } else {
            split.child(side)
        };
    }
    let content = super::dropdown_detail::with_detail(
        rctx,
        split.into_any_element(),
        &filtered,
        index,
        spec.above,
    );
    (content, has_rail)
}

fn side_panel_visible(panel: &DropdownSidePanel) -> bool {
    !panel.items.is_empty()
        || panel
            .footer_picker
            .as_ref()
            .is_some_and(|picker| !picker.options.is_empty())
}

fn render_dropdown_side_panel(
    rctx: &mut RenderCtx<'_, '_>,
    panel: &DropdownSidePanel,
    path: &str,
) -> AnyElement {
    let palette = rctx.palette;
    let col = if rctx.viewport().stack_menu() {
        v_flex().w_full().border_t_1()
    } else {
        v_flex().w(px(220.)).border_l_1()
    };
    let mut col = col
        .flex_shrink_0()
        .justify_between()
        .border_color(palette.hairline_soft);
    if !panel.items.is_empty() {
        let rows: Vec<AnyElement> = panel
            .items
            .iter()
            .enumerate()
            .map(|(idx, item)| render_side_panel_item(rctx, item, path, idx))
            .collect();
        col = col.child(
            v_flex()
                .w_full()
                .child(render_side_panel_header(panel, palette))
                .child(v_flex().w_full().p_1p5().gap_0p5().children(rows)),
        );
    }
    if let Some(picker) = panel
        .footer_picker
        .as_ref()
        .filter(|picker| !picker.options.is_empty())
    {
        col = col.child(render_side_panel_footer_picker(
            rctx,
            picker,
            path,
            !panel.items.is_empty(),
        ));
    }
    col.into_any_element()
}

fn render_side_panel_header(panel: &DropdownSidePanel, palette: NachoPalette) -> AnyElement {
    let mut header = h_flex()
        .w_full()
        .h(px(37.))
        .items_center()
        .justify_between()
        .gap_2()
        .px_3()
        .border_b_1()
        .border_color(palette.hairline_soft)
        .bg(palette.panel)
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.muted)
                .flex_shrink_0()
                .child(panel.title.clone()),
        );
    if let Some(subtitle) = panel.subtitle.as_deref().filter(|s| !s.is_empty()) {
        header = header.child(
            div()
                .flex_1()
                .min_w_0()
                .text_right()
                .text_xs()
                .text_color(palette.muted)
                .truncate()
                .child(subtitle.to_owned()),
        );
    }
    header.into_any_element()
}

fn render_side_panel_footer_picker(
    rctx: &mut RenderCtx<'_, '_>,
    picker: &DropdownSegmentPicker,
    path: &str,
    has_top: bool,
) -> AnyElement {
    let palette = rctx.palette;
    let active_opt = picker
        .options
        .iter()
        .find(|opt| opt.active)
        .or_else(|| picker.options.first());
    let segs: Vec<AnyElement> = picker
        .options
        .iter()
        .enumerate()
        .map(|(idx, opt)| render_segment_option(rctx, opt, path, idx))
        .collect();
    let bar = h_flex()
        .w_full()
        .gap_0p5()
        .p(px(2.))
        .rounded(px(8.))
        .bg(palette.panel)
        .children(segs);
    let mut box_el = v_flex().w_full().gap_1p5().px_3().py_2p5();
    if has_top {
        box_el = box_el.border_t_1().border_color(palette.hairline_soft);
    }
    box_el = box_el
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.muted)
                .child(picker.title.clone()),
        )
        .child(bar);
    if let Some(opt) = active_opt {
        box_el = box_el.child(render_segment_meta(opt, palette));
    }
    box_el.into_any_element()
}

fn render_segment_meta(opt: &DropdownSegmentOption, palette: NachoPalette) -> AnyElement {
    v_flex()
        .w_full()
        .gap_0p5()
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text)
                .child(opt.label.clone()),
        )
        .child(
            div()
                .text_size(px(11.5))
                .text_color(palette.muted)
                .child(opt.description.clone()),
        )
        .into_any_element()
}

fn render_segment_option(
    rctx: &mut RenderCtx<'_, '_>,
    opt: &DropdownSegmentOption,
    path: &str,
    idx: usize,
) -> AnyElement {
    let palette = rctx.palette;
    let btn = h_flex()
        .id(SharedString::from(format!("dd-seg-{}-{path}-{idx}", opt.id)))
        .flex_1()
        .h(popup_target(rctx.viewport(), 26.))
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .bg(crate::render_anim::preview::control_fill(
            format!("segment-{}-{path}", opt.id),
            if opt.active { palette.hover } else { gpui::transparent_black() },
            rctx,
        ))
        .child(render_ui_icon(
            &opt.icon,
            13.,
            if opt.active {
                palette.text
            } else {
                palette.muted
            },
        ));
    if opt.disabled {
        return btn.opacity(0.35).into_any_element();
    }
    let req = UiActionReq {
        surface_id: opt.id.clone(),
        plugin_id: opt.plugin_id.clone(),
        service: opt.service.clone(),
        action_id: opt.action_id.clone(),
        payload: opt.payload.clone(),
    };
    let hover_bg = palette.hover;
    let pressed_bg = palette.pressed;
    btn.cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(pressed_bg))
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            this.dispatch_ui_action(req.clone(), cx);
        }))
        .into_any_element()
}

fn render_side_panel_item(
    rctx: &mut RenderCtx<'_, '_>,
    item: &DropdownItem,
    path: &str,
    idx: usize,
) -> AnyElement {
    let palette = rctx.palette;
    let (_, _, hover_bg, pressed_bg) = dropdown_item_colors(item, palette);
    let mut row = h_flex()
        .id(SharedString::from(format!("dd-side-{}-{path}-{idx}", item.id)))
        .w_full()
        .min_w_0()
        .items_center()
        .justify_between()
        .gap_2()
        .px_2p5()
        .py(px(7.))
        .when(compact_menu(rctx.viewport()), |el| el.min_h(px(40.)))
        .rounded(px(7.))
        .bg(crate::render_anim::preview::control_fill(
            format!("side-{}-{path}", item.id),
            if item.active { palette.accent_soft } else { gpui::transparent_black() },
            rctx,
        ))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(13.))
                .font_weight(if item.active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(palette.text)
                .truncate()
                .child(item.label.clone()),
        );
    if item.active {
        row = row.child(
            Icon::empty()
                .path("icons/check.svg")
                .size(px(13.))
                .text_color(palette.accent)
                .flex_shrink_0(),
        );
    }
    if item.disabled {
        return row.opacity(0.45).into_any_element();
    }
    let req = dropdown_item_req(item);
    row.cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(pressed_bg))
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            this.dispatch_ui_action(req.clone(), cx);
        }))
        .into_any_element()
}

fn resolve_dropdown_group(
    app: &NachoApp,
    id: &str,
    groups: &[(String, Option<String>)],
) -> Option<String> {
    resolve_group_selection(app.dropdown_group_choice(id), groups)
}

pub(super) fn resolve_group_selection(
    choice: Option<Option<&str>>,
    groups: &[(String, Option<String>)],
) -> Option<String> {
    match choice {
        Some(Some(name)) if groups.iter().any(|(group, _)| group == name) => Some(name.to_owned()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Edges, Render, ScrollHandle, TestAppContext, Window, size};

    struct Popup(ScrollHandle);

    impl Render for Popup {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let viewport = Viewport::from_window(
                window,
                Edges {
                    top: px(24.),
                    bottom: px(300.),
                    ..Default::default()
                },
            );
            let menu = v_flex()
                .id("popup")
                .w(px(620.))
                .overflow_hidden()
                .track_scroll(&self.0);
            let content = div()
                .w_full()
                .h(px(600.))
                .flex_shrink_0()
                .into_any_element();
            let menu = menu_content(menu, content, viewport);
            render_dropdown_anchor(
                menu.into_any_element(),
                true,
                viewport,
                dropdown_priority(0),
            )
        }
    }

    #[gpui::test]
    fn popup_scrolls_above_keyboard_and_recovers_wide_size(cx: &mut TestAppContext) {
        let scroll = ScrollHandle::default();
        let (_, cx) = cx.add_window_view(|_, _| Popup(scroll.clone()));
        cx.simulate_resize(size(px(320.), px(720.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(scroll.bounds().origin, point(px(10.), px(34.)));
        assert_eq!(scroll.bounds().size, size(px(300.), px(376.)));
        assert_eq!(scroll.max_offset().y, px(224.));
        cx.simulate_resize(size(px(1200.), px(1080.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(scroll.bounds().size, size(px(620.), px(600.)));
        assert_eq!(scroll.max_offset().y, px(0.));
    }
}
