use nacho_contracts::ui::{ButtonVariant, DropdownItem, UiNode};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph, Widget, Wrap};

use unicode_width::UnicodeWidthStr;

use crate::icons;
use crate::markdown;
use crate::render::layout::{VerticalLayout, render_horizontal_children, render_vertical_children};
use crate::render::{RenderCtx, fill_rect};
use crate::state::{ActionSpec, DropdownPopupSpec, HitAction, HitRegion};

pub fn render<'a>(ctx: &mut RenderCtx<'a>, node: &'a UiNode, area: Rect, buf: &mut Buffer) {
    match node {
        UiNode::ActionButton { .. } => render_action_button(ctx, node, area, buf),
        UiNode::ListItem { .. } => render_list_item(ctx, node, area, buf),
        UiNode::ToggleSwitch { .. } => render_toggle(ctx, node, area, buf),
        UiNode::Collapsible { .. } => render_collapsible(ctx, node, area, buf),
        UiNode::TextArea { .. } => render_text_area(ctx, node, area, buf),
        UiNode::TextInput { .. } => render_text_input(ctx, node, area, buf),
        UiNode::Composer { .. } => render_composer(ctx, node, area, buf),
        UiNode::Dropdown { .. } => render_dropdown_trigger(ctx, node, area, buf),
        _ => {}
    }
}

fn render_action_button(ctx: &mut RenderCtx<'_>, node: &UiNode, area: Rect, buf: &mut Buffer) {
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
        loading,
        ..
    } = node
    else {
        return;
    };
    let empty = *variant == ButtonVariant::CircleSend
        && !field_ids.is_empty()
        && field_ids.iter().all(|id| ctx.state.inputs.get(id).is_none_or(|b| b.text().trim().is_empty()));
    let inactive = *disabled || *loading || empty;
    let focused = !inactive && ctx.is_focused(id);
    let glyph = icons::button_glyph(*variant, icon.as_deref());
    let label = label.as_deref().unwrap_or_default();
    let body = button_caption(glyph, label, *loading, ctx.state.spinner_frame);
    let text = markdown::truncate(&body, usize::from(area.width));
    let style = button_style(ctx, *variant, inactive, focused);
    Paragraph::new(text).style(style).render(area, buf);
    if !inactive {
        let spec = ActionSpec {
            surface_id: id.clone(),
            service: service.clone(),
            plugin_id: plugin_id.clone(),
            action_id: action_id.clone(),
            payload: payload.clone(),
            field_ids: field_ids.clone(),
        };
        ctx.record_hit(HitRegion {
            id: id.clone(),
            rect: area,
            action: if *variant == ButtonVariant::CircleSend {
                HitAction::Submit(spec)
            } else {
                HitAction::Dispatch(spec)
            },
            focusable: true,
        });
    }
}

fn button_caption(icon: Option<&str>, label: &str, loading: bool, frame: usize) -> String {
    let glyph = if loading { Some(icons::spinner_glyph(frame)) } else { icon };
    match glyph {
        Some(mark) if label.is_empty() => format!(" {mark} "),
        Some(mark) if icon.is_none() => format!("{mark} {label}"),
        Some(mark) => format!(" {mark} {label} "),
        None => format!(" {label} "),
    }
}

fn button_style(
    ctx: &RenderCtx<'_>,
    variant: ButtonVariant,
    inactive: bool,
    focused: bool,
) -> Style {
    let (fg, bg) = button_colors(ctx, variant, inactive, focused);
    let mut style = Style::default().fg(fg).bg(bg);
    if focused
        || matches!(
            variant,
            ButtonVariant::Primary
                | ButtonVariant::SplitPrimary
                | ButtonVariant::SplitMenu
                | ButtonVariant::CircleSend
        )
    {
        style = style.add_modifier(Modifier::BOLD);
    }
    if focused {
        style = style.add_modifier(Modifier::UNDERLINED);
    }
    style
}

fn button_colors(
    ctx: &RenderCtx<'_>,
    variant: ButtonVariant,
    disabled: bool,
    focused: bool,
) -> (ratatui::style::Color, ratatui::style::Color) {
    if disabled {
        return (ctx.palette.muted, ctx.parent_bg);
    }
    match variant {
        ButtonVariant::Primary
        | ButtonVariant::SplitPrimary
        | ButtonVariant::SplitMenu
        | ButtonVariant::CircleSend => (ctx.palette.contrast_on_accent(), ctx.palette.accent),
        ButtonVariant::CircleStop => (crate::theme::contrast_ink(ctx.palette.danger), ctx.palette.danger),
        ButtonVariant::Danger => {
            (ctx.palette.danger, ctx.palette.danger_soft)
        }
        ButtonVariant::Secondary => (
            if focused { ctx.palette.accent } else { ctx.palette.text },
            ctx.palette.hover,
        ),
        ButtonVariant::Ghost | ButtonVariant::Icon | ButtonVariant::CompactIcon => (
            if focused { ctx.palette.text } else { ctx.palette.muted },
            if focused { ctx.palette.hover } else { ctx.parent_bg },
        ),
    }
}

fn render_list_item(ctx: &mut RenderCtx<'_>, node: &UiNode, area: Rect, buf: &mut Buffer) {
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
        return;
    };
    let focused = ctx.is_focused(id);
    let bg = if *active || focused {
        ctx.palette.hover
    } else {
        ctx.parent_bg
    };
    fill_rect(buf, area, Style::default().bg(bg));
    let header = list_item_header(
        ctx,
        (icon.as_deref(), title, badge.as_deref(), trailing.as_deref()),
        (*active, focused, bg, area.width),
    );
    Paragraph::new(header).render(Rect::new(area.x, area.y, area.width, 1), buf);
    if area.height >= 2
        && let Some(sub) = subtitle.as_deref().filter(|s| !s.is_empty())
    {
        let sub_text = markdown::truncate(&format!("  {sub}"), usize::from(area.width));
        Paragraph::new(sub_text)
            .style(Style::default().fg(ctx.palette.muted).bg(bg))
            .render(Rect::new(area.x, area.y + 1, area.width, 1), buf);
    }
    ctx.record_hit(HitRegion {
        id: id.clone(),
        rect: area,
        action: HitAction::Dispatch(ActionSpec {
            surface_id: id.clone(),
            service: service.clone(),
            plugin_id: plugin_id.clone(),
            action_id: action_id.clone(),
            payload: payload.clone(),
            field_ids: Vec::new(),
        }),
        focusable: true,
    });
}

fn list_item_header(
    ctx: &RenderCtx<'_>,
    parts: (Option<&str>, &str, Option<&str>, Option<&str>),
    flags: (bool, bool, ratatui::style::Color, u16),
) -> Line<'static> {
    let (icon, title, badge, trailing) = parts;
    let (active, focused, bg, width) = flags;
    let lead = if active {
        "▎"
    } else if focused {
        "▸"
    } else {
        " "
    };
    let icon_str = icon
        .map(|name| format!("{} ", icons::glyph(name)))
        .unwrap_or_default();
    let suffix = list_item_suffix(badge, trailing);
    let title_w = usize::from(width)
        .saturating_sub(2 + suffix.width())
        .max(1);
    let left_text = markdown::truncate(&format!("{icon_str}{title}"), title_w);
    let title_fg = if active || focused {
        ctx.palette.accent
    } else {
        ctx.palette.text
    };
    let mut style = Style::default().fg(title_fg).bg(bg);
    if active {
        style = style.add_modifier(Modifier::BOLD);
    }
    let mut spans = vec![
        Span::styled(lead.to_owned(), Style::default().fg(ctx.palette.accent).bg(bg)),
        Span::styled(format!(" {left_text}"), style),
    ];
    if !suffix.is_empty() {
        spans.push(Span::styled(
            format!(" {suffix}"),
            Style::default().fg(ctx.palette.muted).bg(bg),
        ));
    }
    Line::from(spans)
}

fn list_item_suffix(badge: Option<&str>, trailing: Option<&str>) -> String {
    match (badge, trailing) {
        (Some(b), Some(t)) => format!("[{b}] {t}"),
        (Some(b), None) => format!("[{b}]"),
        (None, Some(t)) => t.to_owned(),
        (None, None) => String::new(),
    }
}

fn render_toggle(ctx: &mut RenderCtx<'_>, node: &UiNode, area: Rect, buf: &mut Buffer) {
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
        return;
    };
    let focused = ctx.is_focused(id);
    let switch = if *checked { "[● ]" } else { "[ ○]" };
    let switch_fg = if *checked {
        ctx.palette.success
    } else {
        ctx.palette.muted
    };
    let bg = if focused {
        ctx.palette.hover
    } else {
        ctx.parent_bg
    };
    let mut spans = vec![Span::styled(
        switch.to_owned(),
        Style::default().fg(switch_fg).bg(bg).add_modifier(Modifier::BOLD),
    )];
    if let Some(text) = label.as_deref() {
        spans.push(Span::styled(
            format!(" {text}"),
            Style::default().fg(ctx.palette.text).bg(bg),
        ));
    }
    Paragraph::new(Line::from(spans)).render(area, buf);
    let mut payload = payload.clone();
    if let Some(map) = payload.as_object_mut() {
        map.insert("checked".to_owned(), serde_json::Value::Bool(!*checked));
    } else {
        payload = serde_json::json!({ "checked": !*checked });
    }
    ctx.record_hit(HitRegion {
        id: id.clone(),
        rect: area,
        action: HitAction::Dispatch(ActionSpec {
            surface_id: id.clone(),
            service: service.clone(),
            plugin_id: plugin_id.clone(),
            action_id: action_id.clone(),
            payload,
            field_ids: Vec::new(),
        }),
        focusable: true,
    });
}

fn render_collapsible<'a>(
    ctx: &mut RenderCtx<'a>,
    node: &'a UiNode,
    area: Rect,
    buf: &mut Buffer,
) {
    let UiNode::Collapsible {
        id,
        title,
        subtitle,
        trailing,
        icon,
        tone,
        default_open,
        children,
        ..
    } = node
    else {
        return;
    };
    let open = ctx.state.is_collapsible_open(id, *default_open);
    let focused = ctx.is_focused(id);
    let arrow = if open { "▾" } else { "▸" };
    let bg = if focused { ctx.palette.hover } else { ctx.parent_bg };
    let icon_s = icon
        .as_deref()
        .map(|name| format!("{} ", icons::glyph(name)))
        .unwrap_or_default();
    let (label, suffix) = if icon.is_none() && subtitle.is_none() && trailing.is_none() {
        (title.clone(), format!(" {arrow}"))
    } else {
        let mut label = format!("{arrow} {icon_s}{title}");
        if let Some(sub) = subtitle.as_deref().filter(|s| !s.is_empty()) {
            label.push_str(&format!(" · {sub}"));
        }
        let suffix = trailing
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|trail| format!(" ({trail})"))
            .unwrap_or_default();
        (label, suffix)
    };
    let available = area.width.saturating_sub(crate::measure::str_cols(&suffix));
    let label = markdown::truncate(&label, usize::from(available.max(5).min(area.width)));
    let header_rect = Rect::new(area.x, area.y, area.width, 1);
    Paragraph::new(format!("{label}{suffix}"))
        .style(Style::default().fg(ctx.palette.tone(*tone)).bg(bg))
        .render(header_rect, buf);
    ctx.record_hit(HitRegion {
        id: id.clone(),
        rect: header_rect,
        action: HitAction::ToggleCollapsible(id.clone()),
        focusable: true,
    });
    if open && area.height > 1 {
        let body_rect = Rect::new(
            area.x.saturating_add(2),
            area.y + 1,
            area.width.saturating_sub(2),
            area.height - 1,
        );
        render_vertical_children(ctx, children, body_rect, VerticalLayout::default(), buf);
    }
}

fn render_text_area(ctx: &mut RenderCtx<'_>, node: &UiNode, area: Rect, buf: &mut Buffer) {
    let UiNode::TextArea { field_id, placeholder, value } = node else {
        return;
    };
    let id = format!("input:{field_id}");
    let focused = ctx.is_focused(&id);
    let inner = draw_input_frame(ctx, focused, area, buf);
    let input = ctx.state.ensure_input(field_id, value);
    let (line, col) = if focused { input.cursor_line_col() } else { (0, 0) };
    let top = line.saturating_sub(usize::from(inner.height.saturating_sub(1)));
    let left = col.saturating_sub(usize::from(inner.width.saturating_sub(1)));
    let (text, fg) = if input.is_empty() {
        (placeholder.as_str(), ctx.palette.muted)
    } else {
        (input.text(), ctx.palette.text)
    };
    Paragraph::new(text)
        .style(Style::default().fg(fg).bg(ctx.palette.surface))
        .scroll((top as u16, left as u16))
        .render(inner, buf);
    if focused && !inner.is_empty() {
        ctx.state.cursor_pos = Some((inner.x + (col - left) as u16, inner.y + (line - top) as u16));
    }
    ctx.record_hit(HitRegion {
        id,
        rect: area,
        action: HitAction::FocusInput {
            field_id: field_id.clone(),
            submit: None,
            bindings: Vec::new(),
            multiline: true,
        },
        focusable: true,
    });
}

fn render_text_input(ctx: &mut RenderCtx<'_>, node: &UiNode, area: Rect, buf: &mut Buffer) {
    let UiNode::TextInput {
        field_id,
        placeholder,
        value,
        masked,
        service,
        plugin_id,
        submit_action,
        ..
    } = node
    else {
        return;
    };
    ctx.state.ensure_input(field_id, value);
    let focus_id = format!("input:{field_id}");
    let focused = ctx.is_focused(&focus_id);
    let inner = draw_input_frame(ctx, focused, area, buf);
    draw_input_value(ctx, (field_id, placeholder, *masked, focused), inner, buf);
    let submit = submit_action.as_ref().map(|action_id| ActionSpec {
        surface_id: field_id.clone(),
        service: service.clone(),
        plugin_id: plugin_id.clone(),
        action_id: action_id.clone(),
        payload: serde_json::json!({}),
        field_ids: vec![field_id.clone()],
    });
    ctx.record_hit(HitRegion {
        id: focus_id,
        rect: area,
        action: HitAction::FocusInput {
            field_id: field_id.clone(),
            submit,
            bindings: Vec::new(),
            multiline: false,
        },
        focusable: true,
    });
}

fn draw_input_frame(ctx: &RenderCtx<'_>, focused: bool, area: Rect, buf: &mut Buffer) -> Rect {
    let border_fg = if focused {
        ctx.palette.accent
    } else {
        ctx.palette.border
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_fg).bg(ctx.palette.surface))
        .style(Style::default().bg(ctx.palette.surface).fg(ctx.palette.text));
    let inner = block.inner(area);
    block.render(area, buf);
    inner
}

fn draw_input_value(
    ctx: &mut RenderCtx<'_>,
    spec: (&str, &str, bool, bool),
    inner: Rect,
    buf: &mut Buffer,
) {
    let (field_id, placeholder, masked, focused) = spec;
    let entry = ctx.state.inputs.get(field_id);
    let is_empty = entry.is_none_or(|b| b.is_empty());
    let display = if is_empty {
        placeholder.to_owned()
    } else if masked {
        entry.map_or_else(String::new, |b| b.masked_text())
    } else {
        entry.map_or_else(String::new, |b| b.text().to_owned())
    };
    let fg = if is_empty {
        ctx.palette.muted
    } else {
        ctx.palette.text
    };
    let padded = if inner.width > 2 {
        Rect::new(inner.x + 1, inner.y, inner.width - 2, inner.height)
    } else {
        inner
    };
    Paragraph::new(markdown::truncate(&display, usize::from(padded.width)))
        .style(Style::default().fg(fg).bg(ctx.palette.surface))
        .render(padded, buf);
    if focused && padded.width > 0 && padded.height > 0 {
        let col = entry.map_or(0, |b| {
            if masked {
                b.masked_cursor_col()
            } else {
                b.cursor_line_col().1
            }
        });
        let cx = padded.x + (col as u16).min(padded.width.saturating_sub(1));
        ctx.state.cursor_pos = Some((cx, padded.y));
    }
}

fn render_composer<'a>(ctx: &mut RenderCtx<'a>, node: &'a UiNode, area: Rect, buf: &mut Buffer) {
    let UiNode::Composer {
        field_id,
        placeholder,
        service,
        plugin_id,
        action_id,
        bottom_left,
        bottom_right,
        submit_bindings,
        ..
    } = node
    else {
        return;
    };
    ctx.state.ensure_input(field_id, "");
    let focus_id = format!("composer:{field_id}");
    let focused = ctx.is_focused(&focus_id);
    let border_fg = if focused {
        ctx.palette.accent
    } else {
        ctx.palette.border
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_fg).bg(ctx.palette.surface))
        .style(Style::default().bg(ctx.palette.surface).fg(ctx.palette.text));
    let inner = block.inner(area);
    block.render(area, buf);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let bar_h = u16::from(inner.height >= 2);
    let text_h = inner.height.saturating_sub(bar_h).max(1);
    let text_rect = Rect::new(inner.x + 1, inner.y, inner.width.saturating_sub(2), text_h);
    render_composer_text(ctx, (field_id, placeholder, focused), text_rect, buf);

    let submit = Some(ActionSpec {
        surface_id: focus_id.clone(), service: service.clone(), plugin_id: plugin_id.clone(),
        action_id: action_id.clone(), payload: serde_json::json!({}), field_ids: vec![field_id.clone()],
    });
    ctx.record_hit(HitRegion {
        id: focus_id,
        rect: text_rect,
        action: HitAction::FocusInput {
            field_id: field_id.clone(),
            submit,
            bindings: submit_bindings.clone().unwrap_or_default(),
            multiline: true,
        },
        focusable: true,
    });

    if bar_h > 0 {
        let bar_rect = Rect::new(inner.x, inner.y + text_h, inner.width, 1);
        let prev_bg = ctx.parent_bg;
        ctx.parent_bg = ctx.palette.surface;
        render_composer_toolbar(ctx, bottom_left, bottom_right, bar_rect, buf);
        ctx.parent_bg = prev_bg;
    }
}

fn render_composer_text(
    ctx: &mut RenderCtx<'_>,
    spec: (&str, &str, bool),
    rect: Rect,
    buf: &mut Buffer,
) {
    let (field_id, placeholder, focused) = spec;
    let entry = ctx.state.inputs.get(field_id);
    let is_empty = entry.is_none_or(|b| b.is_empty());
    let text = if is_empty {
        placeholder.to_owned()
    } else {
        entry.map_or_else(String::new, |b| b.text().to_owned())
    };
    let fg = if is_empty {
        ctx.palette.muted
    } else {
        ctx.palette.text
    };
    Paragraph::new(text)
        .style(Style::default().fg(fg).bg(ctx.palette.surface))
        .wrap(Wrap { trim: false })
        .render(rect, buf);
    if focused && rect.width > 0 && rect.height > 0 {
        let (line, col) = entry.map_or((0, 0), |b| b.cursor_line_col());
        let cx = rect.x + (col as u16).min(rect.width.saturating_sub(1));
        let cy = rect.y + (line as u16).min(rect.height.saturating_sub(1));
        ctx.state.cursor_pos = Some((cx, cy));
    }
}

fn render_composer_toolbar<'a>(
    ctx: &mut RenderCtx<'a>,
    left: &'a [UiNode],
    right: &'a [UiNode],
    bar: Rect,
    buf: &mut Buffer,
) {
    let right_w: u16 = right
        .iter()
        .map(|n| crate::measure::measure_width(n, ctx.state))
        .fold(0u16, u16::saturating_add)
        .saturating_add(right.len().saturating_sub(1) as u16)
        .min(bar.width);
    let left_w = bar.width.saturating_sub(right_w.saturating_add(1));
    if left_w > 0 && !left.is_empty() {
        render_horizontal_children(ctx, left, Rect::new(bar.x, bar.y, left_w, 1), (1, None), buf);
    }
    if right_w > 0 && !right.is_empty() {
        let rx = bar.x + bar.width.saturating_sub(right_w);
        render_horizontal_children(ctx, right, Rect::new(rx, bar.y, right_w, 1), (1, None), buf);
    }
}

fn dropdown_label(
    ctx: &RenderCtx<'_>,
    node: &UiNode,
    area: Rect,
    focused: bool,
    is_open: bool,
) -> Paragraph<'static> {
    let UiNode::Dropdown {
        label, icon, variant, ..
    } = node
    else {
        return Paragraph::default();
    };
    let arrow = if is_open { "▴" } else { "▾" };
    let active = focused || is_open;
    if *variant == ButtonVariant::SplitMenu {
        let mut style = Style::default()
            .fg(ctx.palette.contrast_on_accent())
            .bg(ctx.palette.accent);
        if active {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        return Paragraph::new(format!("│{arrow} ")).style(style);
    }
    let (fg, subtitle_fg, bg) = if active {
        (ctx.palette.accent, ctx.palette.accent, ctx.palette.hover)
    } else {
        (ctx.palette.text, ctx.palette.muted, ctx.parent_bg)
    };
    let icon_s = icon
        .as_deref()
        .map(|name| format!("{} ", icons::glyph(name)))
        .unwrap_or_default();
    let subtitle = crate::measure::dropdown_subtitle(node)
        .map(|text| Span::styled(format!(" {text}"), Style::default().fg(subtitle_fg)))
        .unwrap_or_default();
    let caption = dropdown_caption(&icon_s, label, subtitle, arrow, area.width);
    Paragraph::new(caption).style(Style::default().fg(fg).bg(bg))
}

fn render_dropdown_trigger(ctx: &mut RenderCtx<'_>, node: &UiNode, area: Rect, buf: &mut Buffer) {
    let UiNode::Dropdown {
        id,
        placement,
        items,
        side_panel,
        header_action,
        rail_actions,
        on_open_action,
        ..
    } = node
    else {
        return;
    };
    let spec = DropdownPopupSpec {
        id: id.clone(),
        anchor: area,
        placement: *placement,
        items: order_pinned_items(items),
        side_panel: side_panel.clone(),
        header_action: header_action.clone(),
        rail_actions: rail_actions.clone(),
        on_open_action: on_open_action.clone(),
    };
    sync_open_dropdown(ctx.state, id, &spec);
    let focused = ctx.is_focused(id);
    let is_open = ctx
        .state
        .open_dropdown
        .as_ref()
        .is_some_and(|dd| dd.spec.id == *id);
    dropdown_label(ctx, node, area, focused, is_open).render(area, buf);
    ctx.record_hit(HitRegion {
        id: id.clone(),
        rect: area,
        action: HitAction::OpenDropdown(Box::new(spec)),
        focusable: true,
    });
}

fn dropdown_caption(
    icon: &str,
    label: &str,
    subtitle: Span<'static>,
    arrow: &str,
    width: u16,
) -> Line<'static> {
    let width = usize::from(width);
    let caption_w = label.width() + subtitle.width();
    if icon.width() + caption_w + 4 <= width {
        return Line::from(vec![
            Span::raw(format!(" {icon}{label}")),
            subtitle,
            Span::raw(format!(" {arrow} ")),
        ]);
    }
    let mut line = Line::from(markdown::truncate(label, width));
    if caption_w <= width {
        line.push_span(subtitle);
    }
    if line.width() + 2 <= width {
        line.push_span(format!(" {arrow}"));
    }
    line
}

fn order_pinned_items(items: &[DropdownItem]) -> Vec<DropdownItem> {
    if !items
        .iter()
        .any(|item| item.pin.as_ref().is_some_and(|pin| pin.pinned))
    {
        return items.to_vec();
    }
    let mut pinned = Vec::new();
    let mut unpinned = Vec::new();
    for item in items {
        if item.pin.as_ref().is_some_and(|pin| pin.pinned) {
            pinned.push(item.clone());
        } else {
            unpinned.push(item.clone());
        }
    }
    pinned.extend(unpinned);
    pinned
}

fn sync_open_dropdown(state: &mut crate::state::TuiState, id: &str, spec: &DropdownPopupSpec) {
    let Some(open) = state.open_dropdown.as_mut() else {
        return;
    };
    if open.spec.id != id {
        return;
    }
    open.spec = spec.clone();
    open.selected = open
        .selected
        .min(open.spec.items.len().saturating_sub(1));
    if let Some(panel) = &open.spec.side_panel
        && !panel.items.is_empty()
    {
        open.side_selected = open.side_selected.min(panel.items.len() - 1);
    } else {
        open.side_selected = 0;
        open.side_focused = false;
    }
}
