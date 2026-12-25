use nacho_contracts::ui::{
    Align, Axis, BorderSide, Justify, NodeStyle, ScrollMode, UiActionTarget, UiNode,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::widgets::{Block, BorderType, Borders, Widget};

use crate::measure::{
    self, distribute_horizontal, distribute_vertical, gap_cells, is_skipped, pad_x, pad_y,
    px_to_cols,
};
use crate::render::{RenderCtx, fill_rect, render_node};
use crate::state::{ActionSpec, HitAction, HitRegion, ScrollRegion, ScrollState, TuiState};
use crate::theme::parse_hex_color;

pub fn render<'a>(ctx: &mut RenderCtx<'a>, node: &'a UiNode, area: Rect, buf: &mut Buffer) {
    if let Some(images) = measure::gallery(node) {
        let names: Vec<_> = images
            .iter()
            .filter_map(|image| match image {
                UiNode::Image { alt, .. } => alt.as_deref(),
                _ => None,
            })
            .collect();
        let label = if names.is_empty() {
            "images".into()
        } else {
            names.join(", ")
        };
        ratatui::widgets::Paragraph::new(format!("[{label}]"))
            .style(Style::default().fg(ctx.palette.muted).bg(ctx.parent_bg))
            .render(area, buf);
        return;
    }
    match node {
        UiNode::Box { style, children } => render_box_node(ctx, style, children, area, buf),
        UiNode::Clickable { .. } => render_clickable(ctx, node, area, buf),
        UiNode::Scroll { .. } => render_scroll_node(ctx, node, area, buf),
        UiNode::SplitPane {
            id,
            axis,
            initial_ratio_pct,
            first,
            second,
            ..
        } => render_split(ctx, (id, *axis, *initial_ratio_pct), (first, second), area, buf),
        UiNode::Column { gap, children } => {
            render_vertical_children(
                ctx,
                children,
                area,
                VerticalLayout {
                    gap: gap_cells(*gap, Axis::Vertical),
                    ..VerticalLayout::default()
                },
                buf,
            );
        }
        UiNode::Row { gap, children } => render_row(ctx, children, *gap, area, buf),
        UiNode::Grid {
            columns,
            gap,
            children,
        } => render_grid(ctx, (*columns, *gap), children, area, buf),
        UiNode::Card {
            title,
            tone,
            children,
        } => render_card(ctx, (title.as_deref(), *tone), children, area, buf),
        _ => {}
    }
}

fn render_row<'a>(
    ctx: &mut RenderCtx<'a>,
    children: &'a [UiNode],
    gap: u16,
    area: Rect,
    buf: &mut Buffer,
) {
    let layout = (gap_cells(gap, Axis::Horizontal), None);
    if area.height >= 2
        && let Some(index) = measure::action_row_break(children, gap, area.width, ctx.state)
    {
        let (start, end) = children.split_at(index);
        let first = Rect::new(area.x, area.y, area.width, 1);
        let second = Rect::new(area.x, area.y + 1, area.width, 1);
        render_horizontal_children(ctx, start, first, layout, buf);
        render_horizontal_children(ctx, end, second, layout, buf);
    } else {
        render_horizontal_children(ctx, children, area, layout, buf);
    }
}

fn render_clickable<'a>(ctx: &mut RenderCtx<'a>, node: &'a UiNode, area: Rect, buf: &mut Buffer) {
    let UiNode::Clickable {
        id,
        style,
        active,
        service,
        plugin_id,
        action_id,
        payload,
        children,
        ..
    } = node
    else {
        return;
    };
    let mut merged = style.clone();
    if (*active || ctx.is_focused(id)) && merged.bg.is_none() {
        merged.bg = Some(nacho_contracts::ui::SurfaceBg::Hover);
    }
    render_box(ctx, &merged, children, area, buf);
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

fn render_box_node<'a>(
    ctx: &mut RenderCtx<'a>,
    style: &NodeStyle,
    children: &'a [UiNode],
    area: Rect,
    buf: &mut Buffer,
) {
    if let Some(form) = style.local_form.as_deref()
        && let Some(page) = ctx.state.forms.render(form, children)
    {
        let mut local = RenderCtx {
            palette: ctx.palette,
            state: ctx.state,
            overlays: Vec::new(),
            italic: ctx.italic,
            parent_bg: ctx.parent_bg,
        };
        render_box(&mut local, style, &page, area, buf);
    } else {
        render_box(ctx, style, children, area, buf);
    }
}

fn render_box<'a>(
    ctx: &mut RenderCtx<'a>,
    style: &NodeStyle,
    children: &'a [UiNode],
    area: Rect,
    buf: &mut Buffer,
) {
    let boxed = apply_max_width(area, style);
    let bg = resolve_box_bg(ctx, style);
    if let Some(bg_color) = bg {
        fill_rect(buf, boxed, Style::default().bg(bg_color));
    }
    let inner = draw_box_border(ctx, style, boxed, bg, buf);
    let inner = inset_rect(inner, pad_x(style), pad_y(style));
    let prev_italic = ctx.italic;
    ctx.italic = style.italic.unwrap_or(prev_italic);
    if let (
        Some(action),
        [
            UiNode::TextInput {
                service,
                plugin_id,
                field_id,
                masked: false,
                ..
            },
        ],
    ) = (&style.change_action, children)
    {
        ctx.state.change_actions.insert(
            field_id.clone(),
            ActionSpec {
                surface_id: field_id.clone(),
                service: service.clone(),
                plugin_id: plugin_id.clone(),
                action_id: action.clone(),
                payload: serde_json::Value::Null,
                field_ids: vec![field_id.clone()],
            },
        );
    }
    let prev_bg = ctx.parent_bg;
    if let Some(bg_color) = bg {
        ctx.parent_bg = bg_color;
    }
    match style.axis {
        Axis::Vertical => render_vertical_children(
            ctx,
            children,
            inner,
            VerticalLayout {
                gap: gap_cells(style.gap.unwrap_or(0), Axis::Vertical),
                justify: style.justify,
                align: style.align,
            },
            buf,
        ),
        Axis::Horizontal => render_horizontal_box(ctx, children, inner, style, buf),
    }
    ctx.italic = prev_italic;
    ctx.parent_bg = prev_bg;
    render_width_grip(ctx, style, boxed, buf);
}

fn render_width_grip(ctx: &mut RenderCtx<'_>, style: &NodeStyle, area: Rect, buf: &mut Buffer) {
    let (Some(spec), Some(id)) = (&style.resize_width, &style.key) else {
        return;
    };
    let limits = measure::width_limits(spec, buf.area.width);
    if limits.0 >= limits.1 || area.width == 0 {
        return;
    }
    let rect = Rect::new(area.right() - 1, area.y, 1, area.height);
    draw_split_divider(ctx, rect, Axis::Horizontal, buf);
    ctx.record_hit(HitRegion {
        id: format!("resize:{id}"),
        rect,
        action: HitAction::DragWidth(Box::new(crate::state::WidthDrag {
            id: id.clone(),
            start: area.width,
            width: area.width,
            x: area.x,
            limits,
            target: spec.on_resize.clone(),
        })),
        focusable: false,
    });
}

fn render_horizontal_box<'a>(
    ctx: &mut RenderCtx<'a>,
    children: &'a [UiNode],
    area: Rect,
    style: &NodeStyle,
    buf: &mut Buffer,
) {
    let layout = (gap_cells(style.gap.unwrap_or(0), Axis::Horizontal), style.justify);
    if area.height > 1
        && style.height.is_none()
        && let Some((label, control)) = measure::stacked_control(children, area.width, ctx.state)
    {
        let first = Rect::new(area.x, area.y, area.width, area.height - 1);
        let last = Rect::new(area.x, area.bottom() - 1, area.width, 1);
        render_horizontal_children(ctx, label, first, layout, buf);
        render_node(ctx, control, last, buf);
    } else {
        render_horizontal_children(ctx, children, area, layout, buf);
    }
}

fn apply_max_width(area: Rect, style: &NodeStyle) -> Rect {
    let Some(max_px) = style.max_width else {
        return area;
    };
    let max_cols = px_to_cols(max_px);
    if area.width <= max_cols {
        return area;
    }
    let x = if style.center_x {
        area.x + (area.width - max_cols) / 2
    } else {
        area.x
    };
    Rect::new(x, area.y, max_cols, area.height)
}

fn resolve_box_bg(ctx: &RenderCtx<'_>, style: &NodeStyle) -> Option<ratatui::style::Color> {
    if let Some(custom) = style
        .colors
        .as_ref()
        .and_then(|c| c.bg.as_deref())
        .and_then(parse_hex_color)
    {
        return Some(custom);
    }
    style.bg.and_then(|bg| ctx.palette.surface_bg(bg))
}

fn draw_box_border(
    ctx: &RenderCtx<'_>,
    style: &NodeStyle,
    area: Rect,
    bg: Option<ratatui::style::Color>,
    buf: &mut Buffer,
) -> Rect {
    let Some(side) = style.border else {
        return area;
    };
    if side == BorderSide::All && (area.width <= 4 || area.height < 3) {
        return area;
    }
    let borders = match side {
        BorderSide::All => Borders::ALL,
        BorderSide::Top => Borders::TOP,
        BorderSide::Bottom => Borders::BOTTOM,
        BorderSide::Left => Borders::LEFT,
        BorderSide::Right => Borders::RIGHT,
    };
    let border_fg = style
        .colors
        .as_ref()
        .and_then(|c| c.border.as_deref())
        .and_then(parse_hex_color)
        .unwrap_or(ctx.palette.border);
    let mut border_style = Style::default().fg(border_fg);
    if let Some(bg_color) = bg.or(Some(ctx.parent_bg)) {
        border_style = border_style.bg(bg_color);
    }
    let block = Block::default()
        .borders(borders)
        .border_type(BorderType::Rounded)
        .border_style(border_style);
    let inner = block.inner(area);
    block.render(area, buf);
    inner
}

fn inset_rect(rect: Rect, px: u16, py: u16) -> Rect {
    let dx = px.min(rect.width / 2);
    let dy = py.min(rect.height / 2);
    Rect::new(
        rect.x.saturating_add(dx),
        rect.y.saturating_add(dy),
        rect.width.saturating_sub(dx.saturating_mul(2)),
        rect.height.saturating_sub(dy.saturating_mul(2)),
    )
}

#[derive(Debug, Clone, Copy, Default)]
pub struct VerticalLayout {
    pub gap: u16,
    pub justify: Option<Justify>,
    pub align: Option<Align>,
}

pub fn render_vertical_children<'a>(
    ctx: &mut RenderCtx<'a>,
    children: &'a [UiNode],
    area: Rect,
    layout: VerticalLayout,
    buf: &mut Buffer,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let mut visible = Vec::new();
    for child in children {
        if matches!(child, UiNode::Overlay { .. }) {
            render_node(ctx, child, area, buf);
        } else if !is_skipped(child) {
            visible.push(child);
        }
    }
    if visible.is_empty() {
        return;
    }
    let heights = distribute_vertical(&visible, area.height, area.width, layout.gap, ctx.state);
    let total_used: u16 = heights
        .iter()
        .copied()
        .fold(0u16, u16::saturating_add)
        .saturating_add(layout.gap.saturating_mul((visible.len().saturating_sub(1)) as u16));
    let mut y = match layout.justify {
        Some(Justify::Center) => area.y + area.height.saturating_sub(total_used) / 2,
        Some(Justify::End) => area.y + area.height.saturating_sub(total_used),
        _ => area.y,
    };
    let bottom = area.y.saturating_add(area.height);
    for (child, h) in visible.into_iter().zip(heights) {
        if y >= bottom {
            break;
        }
        let clamped_h = h.min(bottom.saturating_sub(y));
        if clamped_h > 0 {
            let child_rect = align_child_x(child, area, (y, clamped_h), layout.align, ctx.state);
            render_node(ctx, child, child_rect, buf);
        }
        y = y.saturating_add(clamped_h).saturating_add(layout.gap);
    }
}

fn align_child_x(
    child: &UiNode,
    area: Rect,
    vert: (u16, u16),
    align: Option<Align>,
    state: &TuiState,
) -> Rect {
    let (y, h) = vert;
    let Some(mode) = align.filter(|a| matches!(a, Align::Center | Align::End)) else {
        return Rect::new(area.x, y, area.width, h);
    };
    if measure::flex_weight(child, Axis::Horizontal).is_some() {
        return Rect::new(area.x, y, area.width, h);
    }
    let w = measure::measure_width(child, state).min(area.width).max(1);
    let x = match mode {
        Align::Center => area.x + area.width.saturating_sub(w) / 2,
        Align::End => area.x + area.width.saturating_sub(w),
        _ => area.x,
    };
    Rect::new(x, y, w, h)
}

pub fn render_horizontal_children<'a>(
    ctx: &mut RenderCtx<'a>,
    children: &'a [UiNode],
    area: Rect,
    layout: (u16, Option<Justify>),
    buf: &mut Buffer,
) {
    let (gap, justify) = layout;
    if area.width == 0 || area.height == 0 {
        return;
    }
    let mut visible = Vec::new();
    for child in children {
        if matches!(child, UiNode::Overlay { .. }) {
            render_node(ctx, child, area, buf);
        } else if !is_skipped(child) {
            visible.push(child);
        }
    }
    if visible.is_empty() {
        return;
    }
    let widths = distribute_horizontal(&visible, area.width, gap, ctx.state);
    if justify == Some(Justify::Between) && visible.len() == 2 {
        render_between_pair(ctx, (visible[0], visible[1]), (widths[0], widths[1]), area, buf);
        return;
    }
    let total_used: u16 = widths
        .iter()
        .copied()
        .fold(0u16, u16::saturating_add)
        .saturating_add(gap.saturating_mul((visible.len().saturating_sub(1)) as u16));
    let mut x = match justify {
        Some(Justify::Center) => area.x + area.width.saturating_sub(total_used) / 2,
        Some(Justify::End) => area.x + area.width.saturating_sub(total_used),
        _ => area.x,
    };
    let right = area.x.saturating_add(area.width);
    for (child, w) in visible.into_iter().zip(widths) {
        if x >= right {
            break;
        }
        let clamped_w = w.min(right.saturating_sub(x));
        if clamped_w > 0 {
            render_node(ctx, child, Rect::new(x, area.y, clamped_w, area.height), buf);
        }
        x = x.saturating_add(clamped_w).saturating_add(gap);
    }
}

fn render_between_pair<'a>(
    ctx: &mut RenderCtx<'a>,
    pair: (&'a UiNode, &'a UiNode),
    widths: (u16, u16),
    area: Rect,
    buf: &mut Buffer,
) {
    let left_w = widths.0.min(area.width);
    let right_w = widths.1.min(area.width.saturating_sub(left_w));
    if left_w > 0 {
        render_node(
            ctx,
            pair.0,
            Rect::new(area.x, area.y, left_w, area.height),
            buf,
        );
    }
    if right_w > 0 {
        let rx = area.x + area.width.saturating_sub(right_w);
        render_node(
            ctx,
            pair.1,
            Rect::new(rx, area.y, right_w, area.height),
            buf,
        );
    }
}

struct ScrollSpec<'a> {
    id: &'a str,
    style: &'a NodeStyle,
    mode: ScrollMode,
    on_near_start: Option<&'a UiActionTarget>,
    on_near_end: Option<&'a UiActionTarget>,
    children: &'a [UiNode],
}

fn render_scroll_node<'a>(ctx: &mut RenderCtx<'a>, node: &'a UiNode, area: Rect, buf: &mut Buffer) {
    let UiNode::Scroll {
        id,
        style,
        mode,
        on_near_start,
        on_near_end,
        children,
    } = node
    else {
        return;
    };
    render_scroll(
        ctx,
        ScrollSpec {
            id,
            style,
            mode: *mode,
            on_near_start: on_near_start.as_ref(),
            on_near_end: on_near_end.as_ref(),
            children,
        },
        area,
        buf,
    );
}

fn render_scroll<'a>(ctx: &mut RenderCtx<'a>, spec: ScrollSpec<'a>, area: Rect, buf: &mut Buffer) {
    let boxed = apply_max_width(area, spec.style);
    let bg = resolve_box_bg(ctx, spec.style);
    if let Some(bg_color) = bg {
        fill_rect(buf, boxed, Style::default().bg(bg_color));
    }
    let bordered = draw_box_border(ctx, spec.style, boxed, bg, buf);
    let view = inset_rect(bordered, pad_x(spec.style), pad_y(spec.style));
    if view.width == 0 || view.height == 0 {
        return;
    }
    let gap = gap_cells(spec.style.gap.unwrap_or(0), Axis::Vertical);
    let visible: Vec<&UiNode> = spec.children.iter().filter(|c| !is_skipped(c)).collect();
    let content_w = view.width.saturating_sub(1).max(1);
    let spans = compute_child_spans(&visible, content_w, gap, ctx.state);
    let total_h = spans.last().map_or(0, |span| span.bottom);

    let scroll_y = update_scroll_state(ctx.state, spec.id, spec.mode, total_h, view.height);
    ctx.state.scroll_regions.push(ScrollRegion {
        id: spec.id.to_owned(),
        rect: view,
        mode: spec.mode,
        on_near_start: spec.on_near_start.cloned(),
        on_near_end: spec.on_near_end.cloned(),
    });

    let prev_bg = ctx.parent_bg;
    if let Some(bg_color) = bg {
        ctx.parent_bg = bg_color;
    }
    blit_visible_scroll(ctx, &visible, &spans, (view, content_w, scroll_y), buf);
    ctx.parent_bg = prev_bg;

    if total_h > view.height && view.width >= 2 {
        draw_scrollbar(ctx, view, scroll_y, total_h, buf);
    }
}

struct ChildSpan {
    top: u16,
    bottom: u16,
}

fn compute_child_spans(
    children: &[&UiNode],
    width: u16,
    gap: u16,
    state: &TuiState,
) -> Vec<ChildSpan> {
    let mut spans = Vec::with_capacity(children.len());
    let mut y = 0u16;
    for (idx, child) in children.iter().enumerate() {
        if idx > 0 {
            y = y.saturating_add(gap);
        }
        let h = measure::measure_height(child, width, state).max(1);
        let bottom = y.saturating_add(h);
        spans.push(ChildSpan { top: y, bottom });
        y = bottom;
    }
    spans
}

fn update_scroll_state(
    state: &mut TuiState,
    id: &str,
    mode: ScrollMode,
    content_height: u16,
    viewport_height: u16,
) -> u16 {
    let entry = state.scrolls.entry(id.to_owned()).or_insert_with(|| ScrollState {
        offset: 0,
        content_height,
        viewport_height,
        pinned_tail: mode == ScrollMode::VirtualizedTail,
    });
    entry.content_height = content_height;
    entry.viewport_height = viewport_height;
    entry.clamp(mode);
    entry.offset
}

fn blit_visible_scroll<'a>(
    ctx: &mut RenderCtx<'a>,
    children: &[&'a UiNode],
    spans: &[ChildSpan],
    geom: (Rect, u16, u16),
    buf: &mut Buffer,
) {
    let (view, content_w, scroll_y) = geom;
    let view_bottom = scroll_y.saturating_add(view.height);
    let visible_indices: Vec<usize> = spans
        .iter()
        .enumerate()
        .filter(|(_, span)| span.bottom > scroll_y && span.top < view_bottom)
        .map(|(idx, _)| idx)
        .collect();
    let Some(&first) = visible_indices.first() else {
        return;
    };
    let last = *visible_indices.last().unwrap_or(&first);
    let win_top = spans[first].top;
    let win_h = spans[last].bottom.saturating_sub(win_top).clamp(1, 2048);

    let mut scratch = Buffer::empty(Rect::new(0, 0, content_w, win_h));
    let scratch_area = scratch.area;
    fill_rect(&mut scratch, scratch_area, Style::default().bg(ctx.parent_bg));
    let hit_start = ctx.state.hit_regions.len();
    let prev_cursor = ctx.state.cursor_pos;
    ctx.state.cursor_pos = None;

    for idx in visible_indices {
        let local_y = spans[idx].top.saturating_sub(win_top);
        let h = spans[idx].bottom.saturating_sub(spans[idx].top);
        if local_y >= win_h {
            continue;
        }
        let rect = Rect::new(0, local_y, content_w, h.min(win_h - local_y));
        render_node(ctx, children[idx], rect, &mut scratch);
    }

    let rel_scroll = scroll_y.saturating_sub(win_top);
    copy_buffer_slice(&scratch, rel_scroll, view, content_w, buf);
    translate_hits(&mut ctx.state.hit_regions, hit_start, view, rel_scroll);
    ctx.state.cursor_pos = translate_cursor(ctx.state.cursor_pos, view, rel_scroll).or(prev_cursor);
}

fn copy_buffer_slice(
    scratch: &Buffer,
    rel_scroll: u16,
    view: Rect,
    content_w: u16,
    dest: &mut Buffer,
) {
    let rows = view.height.min(scratch.area.height.saturating_sub(rel_scroll));
    let cols = content_w.min(view.width);
    for dy in 0..rows {
        for dx in 0..cols {
            if let (Some(src), Some(dst)) = (
                scratch.cell((dx, rel_scroll + dy)),
                dest.cell_mut((view.x + dx, view.y + dy)),
            ) {
                *dst = src.clone();
            }
        }
    }
}

fn translate_hits(hits: &mut Vec<HitRegion>, start: usize, view: Rect, rel_scroll: u16) {
    let mut kept = Vec::with_capacity(hits.len().saturating_sub(start));
    for mut hit in hits.drain(start..) {
        let top = i32::from(hit.rect.y) - i32::from(rel_scroll);
        let bottom = top + i32::from(hit.rect.height);
        if bottom <= 0 || top >= i32::from(view.height) {
            continue;
        }
        let clipped_top = top.max(0) as u16;
        let clipped_bottom = bottom.min(i32::from(view.height)) as u16;
        let w = hit.rect.width.min(view.width.saturating_sub(hit.rect.x));
        hit.rect = Rect::new(
            view.x.saturating_add(hit.rect.x),
            view.y.saturating_add(clipped_top),
            w,
            clipped_bottom.saturating_sub(clipped_top),
        );
        if hit.rect.width > 0 && hit.rect.height > 0 {
            kept.push(hit);
        }
    }
    hits.extend(kept);
}

fn translate_cursor(
    cursor: Option<(u16, u16)>,
    view: Rect,
    rel_scroll: u16,
) -> Option<(u16, u16)> {
    let (cx, cy) = cursor?;
    if cy < rel_scroll {
        return None;
    }
    let dy = cy - rel_scroll;
    if dy >= view.height || cx >= view.width {
        return None;
    }
    Some((view.x + cx, view.y + dy))
}

fn draw_scrollbar(ctx: &RenderCtx<'_>, view: Rect, scroll_y: u16, total_h: u16, buf: &mut Buffer) {
    let track_x = view.x + view.width - 1;
    let vh = u32::from(view.height);
    let th = u32::from(total_h.max(1));
    let thumb_h = ((vh * vh) / th).clamp(1, vh) as u16;
    let max_scroll = total_h.saturating_sub(view.height).max(1);
    let thumb_y = ((u32::from(scroll_y) * u32::from(view.height.saturating_sub(thumb_h)))
        / u32::from(max_scroll)) as u16;
    for dy in 0..view.height {
        if let Some(cell) = buf.cell_mut((track_x, view.y + dy)) {
            let in_thumb = dy >= thumb_y && dy < thumb_y + thumb_h;
            cell.set_symbol(if in_thumb { "┃" } else { "│" });
            cell.set_fg(if in_thumb {
                ctx.palette.accent
            } else {
                ctx.palette.border
            });
            cell.set_bg(ctx.parent_bg);
        }
    }
}

fn render_split<'a>(
    ctx: &mut RenderCtx<'a>,
    spec: (&'a str, Axis, u8),
    panes: (&'a UiNode, &'a UiNode),
    area: Rect,
    buf: &mut Buffer,
) {
    let (id, axis, initial_pct) = spec;
    let ratio = ctx.state.split_ratio(id, initial_pct);
    match axis {
        Axis::Horizontal => render_split_horizontal(ctx, (id, ratio), panes, area, buf),
        Axis::Vertical => render_split_vertical(ctx, (id, ratio), panes, area, buf),
    }
}

fn render_split_horizontal<'a>(
    ctx: &mut RenderCtx<'a>,
    spec: (&'a str, u16),
    panes: (&'a UiNode, &'a UiNode),
    area: Rect,
    buf: &mut Buffer,
) {
    let (id, ratio) = spec;
    if area.width < 3 {
        render_node(ctx, panes.0, area, buf);
        return;
    }
    let usable = area.width.saturating_sub(1);
    let first_w =
        ((u32::from(usable) * u32::from(ratio)) / 100).clamp(1, u32::from(usable - 1)) as u16;
    let second_w = usable.saturating_sub(first_w);
    let div_rect = Rect::new(area.x + first_w, area.y, 1, area.height);
    render_node(ctx, panes.0, Rect::new(area.x, area.y, first_w, area.height), buf);
    draw_split_divider(ctx, div_rect, Axis::Horizontal, buf);
    ctx.record_hit(HitRegion {
        id: format!("split:{id}"),
        rect: div_rect,
        action: HitAction::DragSplit {
            id: id.to_owned(),
            axis: Axis::Horizontal,
            area,
        },
        focusable: false,
    });
    render_node(
        ctx,
        panes.1,
        Rect::new(area.x + first_w + 1, area.y, second_w, area.height),
        buf,
    );
}

fn render_split_vertical<'a>(
    ctx: &mut RenderCtx<'a>,
    spec: (&'a str, u16),
    panes: (&'a UiNode, &'a UiNode),
    area: Rect,
    buf: &mut Buffer,
) {
    let (id, ratio) = spec;
    if area.height < 3 {
        render_node(ctx, panes.0, area, buf);
        return;
    }
    let usable = area.height.saturating_sub(1);
    let first_h =
        ((u32::from(usable) * u32::from(ratio)) / 100).clamp(1, u32::from(usable - 1)) as u16;
    let second_h = usable.saturating_sub(first_h);
    let div_rect = Rect::new(area.x, area.y + first_h, area.width, 1);
    render_node(ctx, panes.0, Rect::new(area.x, area.y, area.width, first_h), buf);
    draw_split_divider(ctx, div_rect, Axis::Vertical, buf);
    ctx.record_hit(HitRegion {
        id: format!("split:{id}"),
        rect: div_rect,
        action: HitAction::DragSplit {
            id: id.to_owned(),
            axis: Axis::Vertical,
            area,
        },
        focusable: false,
    });
    render_node(
        ctx,
        panes.1,
        Rect::new(area.x, area.y + first_h + 1, area.width, second_h),
        buf,
    );
}

fn draw_split_divider(ctx: &RenderCtx<'_>, rect: Rect, axis: Axis, buf: &mut Buffer) {
    let symbol = match axis {
        Axis::Horizontal => "│",
        Axis::Vertical => "─",
    };
    let clipped = rect.intersection(buf.area);
    for y in clipped.y..clipped.y + clipped.height {
        for x in clipped.x..clipped.x + clipped.width {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_symbol(symbol);
                cell.set_fg(ctx.palette.border);
                cell.set_bg(ctx.parent_bg);
            }
        }
    }
}

fn render_grid<'a>(
    ctx: &mut RenderCtx<'a>,
    spec: (u8, u16),
    children: &'a [UiNode],
    area: Rect,
    buf: &mut Buffer,
) {
    let (columns, gap_px) = spec;
    let cols = usize::from(columns.max(1));
    let gap_x = gap_cells(gap_px, Axis::Horizontal);
    let gap_y = gap_cells(gap_px, Axis::Vertical);
    let col_w = area
        .width
        .saturating_sub(gap_x.saturating_mul((cols.saturating_sub(1)) as u16))
        / (cols as u16);
    if col_w == 0 {
        return;
    }
    let visible: Vec<&UiNode> = children.iter().filter(|c| !is_skipped(c)).collect();
    let mut y = area.y;
    let bottom = area.y.saturating_add(area.height);
    for chunk in visible.chunks(cols) {
        if y >= bottom {
            break;
        }
        let row_h = chunk
            .iter()
            .map(|c| measure::measure_height(c, col_w, ctx.state))
            .max()
            .unwrap_or(1)
            .min(bottom.saturating_sub(y));
        for (idx, child) in chunk.iter().enumerate() {
            let x = area.x + (col_w + gap_x).saturating_mul(idx as u16);
            render_node(ctx, child, Rect::new(x, y, col_w, row_h), buf);
        }
        y = y.saturating_add(row_h).saturating_add(gap_y);
    }
}

fn render_card<'a>(
    ctx: &mut RenderCtx<'a>,
    spec: (Option<&str>, nacho_contracts::ui::UiTone),
    children: &'a [UiNode],
    area: Rect,
    buf: &mut Buffer,
) {
    let (title, tone) = spec;
    let border_fg = if tone == nacho_contracts::ui::UiTone::Default {
        ctx.palette.border
    } else {
        ctx.palette.tone(tone)
    };
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_fg).bg(ctx.palette.surface))
        .style(Style::default().bg(ctx.palette.surface).fg(ctx.palette.text));
    if let Some(title) = title {
        block = block.title(format!(" {title} "));
    }
    let inner = inset_rect(block.inner(area), 1, 0);
    block.render(area, buf);
    let prev_bg = ctx.parent_bg;
    ctx.parent_bg = ctx.palette.surface;
    render_vertical_children(
        ctx,
        children,
        inner,
        VerticalLayout {
            gap: 1,
            ..VerticalLayout::default()
        },
        buf,
    );
    ctx.parent_bg = prev_bg;
}
