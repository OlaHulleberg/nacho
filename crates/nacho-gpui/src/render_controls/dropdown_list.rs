use gpui::{
    AnyElement, FontWeight, Hsla, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::Input;
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::tooltip::Tooltip;
use gpui_component::{FocusableExt as _, Icon, Sizable as _, Size, h_flex, v_flex};
use nacho_contracts::ui::{
    ButtonVariant, DropdownAction, DropdownItem, DropdownPin, MenuDivider, UiActionReq, UiTone,
};

use crate::assets::resolve_icon_path;
use crate::render_layout::responsive::Viewport;
use crate::theme::{NachoPalette, ui_mono};
use crate::ui_renderer::RenderCtx;

use super::buttons::{hover_icon, render_ui_icon};
use super::dropdown::{
    DROPDOWN_SEARCH_THRESHOLD, DROPDOWN_VISIBLE_LIMIT, compact_menu, popup_target,
};

pub(super) struct DropdownMainCol<'a> {
    pub(super) id: &'a str,
    pub(super) path: &'a str,
    pub(super) stacked: bool,
    pub(super) filtered: &'a [&'a DropdownItem],
    pub(super) footer_items: &'a [&'a DropdownItem],
    pub(super) header_action: Option<&'a DropdownAction>,
    pub(super) fallback_actions: &'a [DropdownAction],
    pub(super) empty_hint: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DropdownActionClick {
    IgnorePending,
    Dispatch { close_menu: bool },
}

pub(super) fn dropdown_action_click(action: &DropdownAction, pending: bool) -> DropdownActionClick {
    if pending {
        DropdownActionClick::IgnorePending
    } else {
        DropdownActionClick::Dispatch {
            close_menu: !action.keep_open,
        }
    }
}

pub(super) fn dropdown_action_spins(action: &DropdownAction, pending: bool) -> bool {
    pending && action.spin_while_pending
}

pub(crate) fn dropdown_action_req(action: &DropdownAction) -> UiActionReq {
    UiActionReq {
        surface_id: action.id.clone(),
        plugin_id: action.plugin_id.clone(),
        service: action.service.clone(),
        action_id: action.action_id.clone(),
        payload: action.payload.clone(),
    }
}

pub(crate) fn dropdown_on_open_req(
    action: Option<&DropdownAction>,
    pending_actions: &std::collections::HashSet<String>,
) -> Option<UiActionReq> {
    let action = action?;
    if pending_actions.contains(action.id.as_str()) {
        return None;
    }
    Some(dropdown_action_req(action))
}

pub(super) fn render_dropdown_main_col(
    rctx: &mut RenderCtx<'_, '_>,
    data: DropdownMainCol<'_>,
) -> AnyElement {
    let mut main_col = v_flex().flex_1().min_w_0();
    if let Some(search_entity) = rctx.app.dropdown_search_entity(data.id) {
        main_col = main_col.child(render_dropdown_search(
            rctx,
            search_entity,
            data.filtered.len(),
            data.header_action,
            data.path,
        ));
    }
    main_col = main_col.child(render_dropdown_list(rctx, &data));
    if !data.footer_items.is_empty() || !data.fallback_actions.is_empty() {
        main_col = main_col.child(render_dropdown_footer(
            rctx,
            data.footer_items,
            data.fallback_actions,
            data.path,
        ));
    }
    main_col.into_any_element()
}

pub(super) const DROPDOWN_MENU_MIN_WIDTH: f32 = 232.;

pub(super) fn dropdown_menu_width(
    variant: ButtonVariant,
    searchable: bool,
    has_rail: bool,
    has_side: bool,
    trigger_width: f32,
) -> Option<f32> {
    let extra = if has_side { 220. } else { 0. };
    if has_rail {
        Some(
            if matches!(variant, ButtonVariant::Secondary) {
                460.
            } else {
                400.
            } + extra,
        )
    } else if searchable {
        Some(
            if matches!(variant, ButtonVariant::Secondary) {
                440.
            } else {
                360.
            } + extra,
        )
    } else if has_side {
        Some(280. + extra)
    } else if matches!(variant, ButtonVariant::Secondary) {
        Some(trigger_width.max(DROPDOWN_MENU_MIN_WIDTH))
    } else {
        None
    }
}

pub(super) fn apply_dropdown_menu_width(
    menu: gpui::Stateful<gpui::Div>,
    fixed_width: Option<f32>,
) -> gpui::Stateful<gpui::Div> {
    match fixed_width {
        Some(width) => menu.w(px(width)),
        None => menu.min_w(px(DROPDOWN_MENU_MIN_WIDTH)).max_w(px(340.)),
    }
}

pub(super) fn collect_dropdown_groups(items: &[DropdownItem]) -> Vec<(String, Option<String>)> {
    let mut groups: Vec<(String, Option<String>)> = Vec::new();
    for item in items {
        let Some(name) = item.group.as_deref().filter(|g| !g.trim().is_empty()) else {
            continue;
        };
        if !groups.iter().any(|(known, _)| known == name) {
            groups.push((name.to_owned(), item.group_icon.clone()));
        }
    }
    groups
}

pub(super) fn split_footer_items(
    items: &[DropdownItem],
    has_rail: bool,
) -> (Vec<&DropdownItem>, Vec<&DropdownItem>) {
    if !has_rail {
        return (items.iter().collect(), Vec::new());
    }
    let mut body = Vec::with_capacity(items.len());
    let mut footer = Vec::new();
    for item in items {
        if item.group.is_none() && item.divider == MenuDivider::Before {
            footer.push(item);
        } else {
            body.push(item);
        }
    }
    (body, footer)
}

pub(super) struct DropdownRailData<'a> {
    pub(super) id: &'a str,
    pub(super) path: &'a str,
    pub(super) groups: &'a [(String, Option<String>)],
    pub(super) selected: Option<&'a str>,
    pub(super) rail_actions: &'a [DropdownAction],
}

pub(super) fn render_dropdown_group_rail(
    rctx: &mut RenderCtx<'_, '_>,
    data: DropdownRailData<'_>,
) -> AnyElement {
    let palette = rctx.palette;
    let mut buttons = vec![render_rail_tab(
        rctx,
        RailTabData {
            dropdown_id: data.id,
            tab_key: &format!("rail-all-{}-{}", data.id, data.path),
            group: None,
            tooltip: "All",
            icon: "layout-grid",
            active: data.selected.is_none(),
        },
    )];
    for (idx, (group, icon)) in data.groups.iter().enumerate() {
        buttons.push(render_rail_tab(
            rctx,
            RailTabData {
                dropdown_id: data.id,
                tab_key: &format!("rail-g{idx}-{}-{}", data.id, data.path),
                group: Some(group.as_str()),
                tooltip: group.as_str(),
                icon: icon.as_deref().unwrap_or("sparkles"),
                active: data.selected == Some(group.as_str()),
            },
        ));
    }
    let mut rail = v_flex()
        .w(px(44.))
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .py_1p5()
        .gap_2()
        .bg(palette.code_bg)
        .border_r_1()
        .border_color(palette.hairline_soft)
        .child(v_flex().w_full().items_center().gap_1().children(buttons));
    if !data.rail_actions.is_empty() {
        rail = rail.child(render_dropdown_rail_actions(
            rctx,
            data.rail_actions,
            data.path,
        ));
    }
    rail.into_any_element()
}

fn render_dropdown_rail_actions(
    rctx: &mut RenderCtx<'_, '_>,
    rail_actions: &[DropdownAction],
    path: &str,
) -> AnyElement {
    let actions: Vec<AnyElement> = rail_actions
        .iter()
        .enumerate()
        .map(|(idx, action)| {
            render_dropdown_action_button(
                rctx,
                action,
                &format!("rail-act-{idx}-{}-{path}", action.id),
                DropdownActionBtnStyle {
                    box_px: 32.,
                    radius_px: 7.,
                    icon_px: 15.,
                },
            )
        })
        .collect();
    v_flex()
        .w_full()
        .items_center()
        .pt_1p5()
        .gap_1()
        .border_t_1()
        .border_color(rctx.palette.hairline_soft)
        .children(actions)
        .into_any_element()
}

struct RailTabData<'a> {
    dropdown_id: &'a str,
    tab_key: &'a str,
    group: Option<&'a str>,
    tooltip: &'a str,
    icon: &'a str,
    active: bool,
}

fn render_rail_tab(rctx: &mut RenderCtx<'_, '_>, data: RailTabData<'_>) -> AnyElement {
    let palette = rctx.palette;
    let dd_id = data.dropdown_id.to_owned();
    let group_val = data.group.map(str::to_owned);
    let tip_text = data.tooltip.to_owned();
    let group_id = SharedString::from(format!("rail-grp-{}", data.tab_key));
    let icon_color = if data.active {
        palette.accent
    } else {
        palette.muted
    };
    let mut btn = h_flex()
        .id(SharedString::from(data.tab_key.to_owned()))
        .group(group_id.clone())
        .relative()
        .size(popup_target(rctx.viewport(), 32.))
        .rounded(px(7.))
        .items_center()
        .justify_center()
        .cursor_pointer()
        .bg(if data.active {
            palette.accent_soft
        } else {
            gpui::transparent_black()
        })
        .hover(move |s| s.bg(palette.hover))
        .active(move |s| s.bg(palette.pressed))
        .tooltip(move |window, cx| Tooltip::new(tip_text.clone()).build(window, cx))
        .child(hover_icon(
            data.icon,
            15.,
            icon_color,
            palette.text,
            group_id,
        ));
    if data.active {
        btn = btn.child(
            div()
                .absolute()
                .left((popup_target(rctx.viewport(), 32.) - px(44.)) / 2.)
                .w(px(3.))
                .h(px(20.))
                .rounded(px(2.))
                .bg(palette.accent),
        );
    }
    btn.on_click(rctx.cx.listener(move |this, _, _, cx| {
        this.set_dropdown_group(dd_id.clone(), group_val.clone(), cx);
    }))
    .into_any_element()
}

#[derive(Clone, Copy)]
struct DropdownActionBtnStyle {
    box_px: f32,
    radius_px: f32,
    icon_px: f32,
}

fn render_dropdown_action_icon(
    rctx: &mut RenderCtx<'_, '_>,
    action: &DropdownAction,
    icon_px: f32,
    spinning: bool,
    group_id: SharedString,
) -> AnyElement {
    let palette = rctx.palette;
    if spinning {
        return crate::render_anim::mount_spin_icon_leaf(
            rctx,
            SharedString::from(format!("spin-{group_id}")),
            SharedString::from(resolve_icon_path(&action.icon)),
            px(icon_px),
            palette.accent,
        );
    }
    hover_icon(&action.icon, icon_px, palette.muted, palette.text, group_id)
}

fn render_dropdown_action_button(
    rctx: &mut RenderCtx<'_, '_>,
    action: &DropdownAction,
    key: &str,
    style: DropdownActionBtnStyle,
) -> AnyElement {
    let palette = rctx.palette;
    let pending = rctx.app.pending_actions.contains(action.id.as_str());
    let spinning = dropdown_action_spins(action, pending);
    let group_id = SharedString::from(format!("dd-act-grp-{key}"));
    let tip_text = action.tooltip.clone();
    let icon_el =
        render_dropdown_action_icon(rctx, action, style.icon_px, spinning, group_id.clone());
    let btn = h_flex()
        .id(SharedString::from(key.to_owned()))
        .group(group_id)
        .size(popup_target(rctx.viewport(), style.box_px))
        .rounded(px(style.radius_px))
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .tooltip(move |window, cx| Tooltip::new(tip_text.clone()).build(window, cx))
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .child(icon_el);
    let decision = dropdown_action_click(action, pending);
    let DropdownActionClick::Dispatch { close_menu } = decision else {
        return btn.opacity(0.85).into_any_element();
    };
    let req = dropdown_action_req(action);
    btn.cursor_pointer()
        .hover(move |s| s.bg(palette.hover))
        .active(move |s| s.bg(palette.pressed))
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            if this.pending_actions.contains(req.surface_id.as_str()) {
                return;
            }
            if close_menu {
                this.close_dropdown(cx);
            }
            this.dispatch_ui_action(req.clone(), cx);
        }))
        .into_any_element()
}

fn render_dropdown_fallback_action(
    rctx: &mut RenderCtx<'_, '_>,
    action: &DropdownAction,
    path: &str,
    idx: usize,
) -> AnyElement {
    let palette = rctx.palette;
    let pending = rctx.app.pending_actions.contains(action.id.as_str());
    let spinning = dropdown_action_spins(action, pending);
    let group_id = SharedString::from(format!("dd-fb-grp-{}-{path}-{idx}", action.id));
    let icon_el = render_dropdown_action_icon(rctx, action, 13., spinning, group_id.clone());
    let row = h_flex()
        .id(SharedString::from(format!("dd-fb-{}-{path}-{idx}", action.id)))
        .group(group_id)
        .w_full()
        .min_w_0()
        .items_center()
        .gap_2()
        .px_2p5()
        .py_1p5()
        .when(compact_menu(rctx.viewport()), |el| el.min_h(px(40.)))
        .rounded(px(7.))
        .child(icon_el)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.text)
                .truncate()
                .child(action.tooltip.clone()),
        );
    let DropdownActionClick::Dispatch { close_menu } = dropdown_action_click(action, pending)
    else {
        return row.opacity(0.75).into_any_element();
    };
    let req = dropdown_action_req(action);
    row.cursor_pointer()
        .hover(move |s| s.bg(palette.hover))
        .active(move |s| s.bg(palette.pressed))
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            if this.pending_actions.contains(req.surface_id.as_str()) {
                return;
            }
            if close_menu {
                this.close_dropdown(cx);
            }
            this.dispatch_ui_action(req.clone(), cx);
        }))
        .into_any_element()
}

fn render_dropdown_footer(
    rctx: &mut RenderCtx<'_, '_>,
    items: &[&DropdownItem],
    fallback_actions: &[DropdownAction],
    path: &str,
) -> AnyElement {
    let mut rows: Vec<AnyElement> = items
        .iter()
        .enumerate()
        .map(|(idx, item)| render_dropdown_item(rctx, item, path, 900 + idx))
        .collect();
    for (idx, action) in fallback_actions.iter().enumerate() {
        rows.push(render_dropdown_fallback_action(rctx, action, path, idx));
    }
    v_flex()
        .w_full()
        .p_1p5()
        .border_t_1()
        .border_color(rctx.palette.hairline_soft)
        .children(rows)
        .into_any_element()
}

fn render_dropdown_search(
    rctx: &mut RenderCtx<'_, '_>,
    state: gpui::Entity<gpui_component::input::InputState>,
    matched: usize,
    header_action: Option<&DropdownAction>,
    path: &str,
) -> AnyElement {
    let palette = rctx.palette;
    let mut bar = h_flex()
        .w_full()
        .h(popup_target(rctx.viewport(), 37.))
        .items_center()
        .gap_2()
        .px_2p5()
        .when(rctx.viewport().tight(), |el| el.px_1().gap_1())
        .border_b_1()
        .border_color(palette.hairline_soft)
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
                .font_family(ui_mono())
                .text_color(palette.muted)
                .flex_shrink_0()
                .child(format!("{matched}")),
        );
    if let Some(action) = header_action {
        bar = bar.child(render_dropdown_action_button(
            rctx,
            action,
            &format!("dd-hdr-act-{}-{path}", action.id),
            DropdownActionBtnStyle {
                box_px: 24.,
                radius_px: 6.,
                icon_px: 13.,
            },
        ));
    }
    bar.child(search_dismiss(rctx)).into_any_element()
}

fn search_dismiss(rctx: &mut RenderCtx<'_, '_>) -> AnyElement {
    let palette = rctx.palette;
    if compact_menu(rctx.viewport()) {
        return h_flex()
            .id("dd-close")
            .role(gpui::Role::Button)
            .aria_label("Close menu")
            .size(px(40.))
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .child(render_ui_icon("x", 14., palette.muted))
            .on_click(rctx.cx.listener(|this, _, _, cx| this.close_dropdown(cx)))
            .into_any_element();
    }
    div()
        .text_xs()
        .font_family(ui_mono())
        .text_color(palette.muted)
        .flex_shrink_0()
        .child("Esc")
        .into_any_element()
}

fn list_height(viewport: Viewport, stacked: bool) -> f32 {
    if stacked {
        (viewport.height - 200.).clamp(88., 300.)
    } else {
        (viewport.height - 160.).clamp(120., 300.)
    }
}

fn render_dropdown_list(rctx: &mut RenderCtx<'_, '_>, data: &DropdownMainCol<'_>) -> AnyElement {
    let (id, path, filtered) = (data.id, data.path, data.filtered);
    let palette = rctx.palette;
    if filtered.is_empty() {
        return div()
            .px_3()
            .py_4()
            .text_xs()
            .text_color(palette.muted)
            .child(data.empty_hint.to_owned())
            .into_any_element();
    }
    let mut rows = build_dropdown_rows(rctx, path, filtered);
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
    if !data.stacked && filtered.len() <= DROPDOWN_SEARCH_THRESHOLD {
        return v_flex()
            .w_full()
            .p_1p5()
            .gap_0p5()
            .children(rows)
            .into_any_element();
    }
    let scroll = &rctx.app.dropdown.cursor.scroll;
    let height = px(list_height(rctx.viewport(), data.stacked));
    v_flex()
        .id(SharedString::from(format!("dd-scroll-{id}-{path}")))
        .w_full()
        .max_h(height)
        .when(!data.stacked, |el| el.h(height))
        .p_1p5()
        .gap_0p5()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .children(rows)
        .vertical_scrollbar(scroll)
        .into_any_element()
}

fn build_dropdown_rows(
    rctx: &mut RenderCtx<'_, '_>,
    path: &str,
    filtered: &[&DropdownItem],
) -> Vec<AnyElement> {
    let palette = rctx.palette;
    let mut rows = Vec::with_capacity(filtered.len().min(DROPDOWN_VISIBLE_LIMIT) + 4);
    let mut current_group: Option<&str> = None;
    for (idx, item) in filtered.iter().take(DROPDOWN_VISIBLE_LIMIT).enumerate() {
        let has_divider = item.divider == MenuDivider::Before;
        if has_divider && !rows.is_empty() {
            rows.push(dropdown_divider(palette));
        }
        let (next_group, header_icon) = dropdown_row_section(item);
        if next_group != current_group {
            if (next_group.is_some() || current_group.is_some()) && !rows.is_empty() && !has_divider {
                rows.push(dropdown_divider(palette));
            }
            if let Some(group) = next_group {
                rows.push(render_dropdown_group_header(group, header_icon, palette));
            }
            current_group = next_group;
        }
        let cursor = &mut rctx.app.dropdown.cursor;
        if cursor.reveal && cursor.id.as_ref() == Some(&item.id) {
            cursor.scroll.scroll_to_item(rows.len());
            cursor.reveal = false;
        }
        rows.push(render_dropdown_item(rctx, item, path, idx));
    }
    rows
}

pub(super) fn is_item_pinned(item: &DropdownItem) -> bool {
    item.pin.as_ref().is_some_and(|pin| pin.pinned)
}

pub(super) fn dropdown_row_section(item: &DropdownItem) -> (Option<&str>, Option<&str>) {
    if is_item_pinned(item) {
        return (Some("Pinned"), Some("star"));
    }
    let sub = item.subgroup.as_deref().filter(|g| !g.trim().is_empty());
    let next_group = sub.or_else(|| item.group.as_deref().filter(|g| !g.trim().is_empty()));
    let header_icon = if sub.is_some() {
        item.subgroup_icon.as_deref().or(item.group_icon.as_deref())
    } else {
        item.group_icon.as_deref()
    };
    (next_group, header_icon)
}

fn dropdown_divider(palette: NachoPalette) -> AnyElement {
    div()
        .w_full()
        .my_1()
        .h(px(1.))
        .bg(palette.hairline_soft)
        .into_any_element()
}

fn render_dropdown_group_header(
    label: &str,
    icon: Option<&str>,
    palette: NachoPalette,
) -> AnyElement {
    let mut row = h_flex()
        .w_full()
        .items_center()
        .gap_1p5()
        .px_2p5()
        .pt_1p5()
        .pb_1();
    if let Some(icon_name) = icon {
        row = row.child(render_ui_icon(icon_name, 12., palette.muted));
    }
    row.child(
        div()
            .text_size(px(11.))
            .line_height(px(14.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette.muted)
            .truncate()
            .child(label.to_owned()),
    )
    .into_any_element()
}

pub(super) fn filter_dropdown_items<'a>(
    items: &[&'a DropdownItem],
    query: &str,
    selected_group: Option<&str>,
) -> Vec<&'a DropdownItem> {
    let tokens: Vec<&str> = query.split_whitespace().collect();
    let mut pinned = Vec::new();
    let mut unpinned = Vec::new();
    for &item in items {
        if let Some(wanted) = selected_group
            && item.group.as_deref() != Some(wanted)
        {
            continue;
        }
        if !tokens.is_empty() && !item_matches_tokens(item, &tokens) {
            continue;
        }
        if is_item_pinned(item) {
            pinned.push(item);
        } else {
            unpinned.push(item);
        }
    }
    pinned.extend(unpinned);
    pinned
}

fn item_matches_tokens(item: &DropdownItem, tokens: &[&str]) -> bool {
    let detail = item.detail.as_ref();
    let fields = [
        Some(item.label.as_str()),
        item.subtitle.as_deref(),
        item.badge.as_deref(),
        item.group.as_deref(),
        item.subgroup.as_deref(),
        detail.and_then(|data| data.identifier.as_deref()),
        detail.and_then(|data| data.description.as_deref()),
    ]
    .into_iter()
    .flatten()
    .chain(detail.into_iter().flat_map(|data| data.tags.iter().map(String::as_str)))
    .map(str::to_ascii_lowercase)
    .collect::<Vec<_>>();
    tokens
        .iter()
        .all(|token| fields.iter().any(|field| field.contains(token)))
}

pub(super) fn dropdown_item_colors(item: &DropdownItem, palette: NachoPalette) -> (Hsla, Hsla, Hsla, Hsla) {
    if item.tone == UiTone::Danger {
        return (
            palette.failed_fg,
            palette.failed_fg,
            palette.failed_bg,
            Hsla {
                a: 0.28,
                ..palette.failed_fg
            },
        );
    }
    if item.active || item.tone == UiTone::Accent {
        return (palette.accent, palette.accent, palette.hover, palette.pressed);
    }
    (palette.muted, palette.text, palette.hover, palette.pressed)
}

fn render_dropdown_item(
    rctx: &mut RenderCtx<'_, '_>,
    item: &DropdownItem,
    path: &str,
    idx: usize,
) -> AnyElement {
    let palette = rctx.palette;
    let group_id = SharedString::from(format!("dd-it-grp-{}-{path}-{idx}", item.id));
    let (icon_fg, icon_hover, hover_bg, pressed_bg) = dropdown_item_colors(item, palette);
    let cursor = &rctx.app.dropdown.cursor;
    let mut row = h_flex()
        .id(SharedString::from(format!("dd-item-{}-{path}-{idx}", item.id)))
        .group(group_id.clone())
        .w_full()
        .min_w_0()
        .items_center()
        .gap_2()
        .px_2p5()
        .py_1p5()
        .when(compact_menu(rctx.viewport()), |el| el.min_h(px(40.)))
        .rounded(px(7.))
        .when(rctx.viewport().tight(), |el| {
            el.gap_1().px_1p5().py_0p5().flex_shrink_0()
        })
        .bg(if cursor.preview && cursor.id.as_ref() == Some(&item.id) {
            hover_bg
        } else if item.active {
            palette.accent_soft
        } else {
            gpui::transparent_black()
        });
    if let Some(icon_name) = item.icon.as_deref() {
        row = row.child(hover_icon(
            icon_name,
            13.,
            icon_fg,
            icon_hover,
            group_id,
        ));
    }
    if cursor.id.is_some() && idx < DROPDOWN_VISIBLE_LIMIT {
        let id = item.id.clone();
        row = row.on_hover(rctx.cx.listener(move |this, hovered: &bool, _, cx| {
            if *hovered {
                this.dropdown.cursor.preview = true;
                this.dropdown.cursor.id = Some(id.clone());
                cx.notify();
            }
        }));
    }
    let text = render_dropdown_item_text(item, palette, rctx.viewport().tight());
    row = append_dropdown_item_meta(row.child(text), item, palette);
    if let Some(pin) = &item.pin {
        row = row.child(render_dropdown_pin_button(rctx, item, pin, path, idx));
    }
    bind_dropdown_item(rctx, row, item, hover_bg, pressed_bg)
}

fn bind_dropdown_item(
    rctx: &RenderCtx<'_, '_>,
    row: gpui::Stateful<gpui::Div>,
    item: &DropdownItem,
    hover_bg: Hsla,
    pressed_bg: Hsla,
) -> AnyElement {
    let palette = rctx.palette;
    if item.disabled {
        return row.opacity(0.45).into_any_element();
    }
    let req = dropdown_item_req(item);
    row.focusable()
        .tab_stop(rctx.app.dropdown.id.is_some())
        .focus_visible(move |s| s.shadow(vec![palette.ring()]))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(pressed_bg))
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            this.close_dropdown(cx);
            this.dispatch_ui_action(req.clone(), cx);
        }))
        .into_any_element()
}

fn render_dropdown_pin_button(
    rctx: &mut RenderCtx<'_, '_>,
    item: &DropdownItem,
    pin: &DropdownPin,
    path: &str,
    idx: usize,
) -> AnyElement {
    let palette = rctx.palette;
    let req = UiActionReq {
        surface_id: format!("pin-{}", item.id),
        plugin_id: item.plugin_id.clone(),
        service: item.service.clone(),
        action_id: pin.action_id.clone(),
        payload: pin.payload.clone(),
    };
    let pinned = rctx.app.dropdown_pin_state(&req, pin.pinned);
    let tip = if pinned { "Unpin" } else { "Pin" };
    let color = if pinned {
        palette.pending_fg
    } else {
        Hsla {
            a: 0.45,
            ..palette.muted
        }
    };
    h_flex()
        .id(SharedString::from(format!("dd-pin-{}-{path}-{idx}", item.id)))
        .size(popup_target(rctx.viewport(), 22.))
        .rounded(px(5.))
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(crate::render_anim::preview::control_fill(
            format!("pin-{}-{path}", item.id), color, rctx,
        ))
        .hover(move |s| s.bg(palette.pressed).text_color(palette.pending_fg))
        .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(rctx.cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.dispatch_pin_action(req.clone(), pinned, cx);
        }))
        .child(Icon::empty().path(resolve_icon_path("star")).size(px(12.)))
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
                .font_family(ui_mono())
                .text_color(palette.muted)
                .max_w(px(128.))
                .min_w_0()
                .truncate()
                .flex_shrink(1.)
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

pub(super) fn dropdown_item_req(item: &DropdownItem) -> UiActionReq {
    UiActionReq {
        surface_id: item.id.clone(),
        plugin_id: item.plugin_id.clone(),
        service: item.service.clone(),
        action_id: item.action_id.clone(),
        payload: item.payload.clone(),
    }
}

fn render_dropdown_item_text(item: &DropdownItem, palette: NachoPalette, wrap: bool) -> AnyElement {
    let label_color = if item.tone == UiTone::Danger {
        palette.failed_fg
    } else {
        palette.text
    };
    let mut col = v_flex().flex_1().min_w_0().gap_0p5().child(
        div()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(label_color)
            .truncate()
            .child(item.label.clone()),
    );
    if let Some(sub) = item.subtitle.as_deref().filter(|s| !s.trim().is_empty()) {
        col = col.child(
            div()
                .text_xs()
                .text_color(palette.muted)
                .when(!wrap, |el| el.truncate())
                .child(sub.to_owned()),
        );
    }
    col.into_any_element()
}

