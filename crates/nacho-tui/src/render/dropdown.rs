use nacho_contracts::ui::{DropdownAction, DropdownItem, MenuDivider, MenuPlacement};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget};

use crate::icons;
use crate::markdown;
use crate::measure;
use crate::render::RenderCtx;
use crate::state::{DropdownPopupSpec, DropdownPopupState, HitAction, HitRegion};

pub fn render_popup(
    ctx: &mut RenderCtx<'_>,
    popup: &DropdownPopupState,
    viewport: Rect,
    buf: &mut Buffer,
) {
    ctx.record_hit(HitRegion {
        id: "dropdown-backdrop".to_owned(),
        rect: viewport,
        action: HitAction::CloseDropdown,
        focusable: false,
    });
    let main_rect = compute_menu_rect(&popup.spec, viewport);
    render_menu_panel(
        ctx,
        MenuPanelSpec {
            items: &popup.spec.items,
            selected: popup.selected,
            focused_panel: !popup.side_focused,
            in_side_panel: false,
            title: None,
            header_action: popup.spec.header_action.as_ref(),
            rail_actions: &popup.spec.rail_actions,
        },
        main_rect,
        buf,
    );
    if let Some(side) = &popup.spec.side_panel {
        let side_rect = compute_side_rect(main_rect, &side.items, viewport);
        render_menu_panel(
            ctx,
            MenuPanelSpec {
                items: &side.items,
                selected: popup.side_selected,
                focused_panel: popup.side_focused,
                in_side_panel: true,
                title: Some(&side.title),
                header_action: None,
                rail_actions: &[],
            },
            side_rect,
            buf,
        );
    }
}

fn compute_menu_rect(spec: &DropdownPopupSpec, viewport: Rect) -> Rect {
    let header_w = spec
        .header_action
        .as_ref()
        .map_or(0, |act| measure::str_cols(&act.tooltip).saturating_add(10));
    let rail_w = spec
        .rail_actions
        .iter()
        .map(|act| measure::str_cols(&act.tooltip).saturating_add(8))
        .max()
        .unwrap_or(0);
    let has_detail = spec.items.iter().any(|item| item.detail.is_some());
    let desired_w = spec
        .items
        .iter()
        .map(item_width)
        .max()
        .unwrap_or(20)
        .max(header_w)
        .max(rail_w)
        .clamp(if has_detail { 40 } else { 22 }, 46)
        .min(viewport.width.saturating_sub(2).max(1));
    let header_rows = if spec.header_action.is_some() { 2 } else { 0 };
    let rail_rows = if spec.rail_actions.is_empty() {
        0
    } else {
        (spec.rail_actions.len() as u16).saturating_add(1)
    };
    let desired_h = menu_rows(&spec.items)
        .saturating_add(if has_detail { 4 } else { 0 })
        .saturating_add(header_rows)
        .saturating_add(rail_rows)
        .saturating_add(2)
        .min(20)
        .min(viewport.height.saturating_sub(2).max(3));
    let x = spec
        .anchor
        .x
        .min(viewport.x + viewport.width.saturating_sub(desired_w));
    let y = match spec.placement {
        MenuPlacement::Top => {
            if spec.anchor.y >= viewport.y + desired_h {
                spec.anchor.y - desired_h
            } else {
                viewport.y
            }
        }
        MenuPlacement::Bottom => {
            let below = spec.anchor.y.saturating_add(spec.anchor.height);
            if below + desired_h <= viewport.y + viewport.height {
                below
            } else {
                spec.anchor.y.saturating_sub(desired_h).max(viewport.y)
            }
        }
    };
    Rect::new(x, y, desired_w, desired_h)
}

fn compute_side_rect(main: Rect, items: &[DropdownItem], viewport: Rect) -> Rect {
    let w = items
        .iter()
        .map(item_width)
        .max()
        .unwrap_or(18)
        .clamp(18, 30)
        .min(viewport.width.saturating_sub(2).max(1));
    let h = (menu_rows(items) + 2)
        .min(16)
        .min(viewport.height.saturating_sub(2).max(3));
    let right_x = main.x.saturating_add(main.width);
    let x = if right_x + w <= viewport.x + viewport.width {
        right_x
    } else {
        main.x.saturating_sub(w).max(viewport.x)
    };
    let y = main
        .y
        .min(viewport.y + viewport.height.saturating_sub(h));
    Rect::new(x, y, w, h)
}

fn item_width(item: &DropdownItem) -> u16 {
    let badge_w = item
        .badge
        .as_deref()
        .map_or(0, |b| measure::str_cols(b).saturating_add(2));
    measure::str_cols(&item.label)
        .saturating_add(badge_w)
        .saturating_add(8)
}

fn item_section(item: &DropdownItem) -> Option<&str> {
    if item.pin.as_ref().is_some_and(|pin| pin.pinned) {
        return Some("Pinned");
    }
    item.subgroup.as_deref().or(item.group.as_deref())
}

fn menu_rows(items: &[DropdownItem]) -> u16 {
    let mut rows = 0u16;
    let mut last_group: Option<&str> = None;
    for (idx, item) in items.iter().enumerate() {
        if item.divider == MenuDivider::Before && idx > 0 {
            rows = rows.saturating_add(1);
        }
        let section = item_section(item);
        if section != last_group && section.is_some() {
            rows = rows.saturating_add(1);
            last_group = section;
        }
        rows = rows.saturating_add(1);
    }
    rows.max(1)
}

struct MenuPanelSpec<'a> {
    items: &'a [DropdownItem],
    selected: usize,
    focused_panel: bool,
    in_side_panel: bool,
    title: Option<&'a str>,
    header_action: Option<&'a DropdownAction>,
    rail_actions: &'a [DropdownAction],
}

fn render_menu_panel(
    ctx: &mut RenderCtx<'_>,
    spec: MenuPanelSpec<'_>,
    rect: Rect,
    buf: &mut Buffer,
) {
    Clear.render(rect, buf);
    let border_fg = if spec.focused_panel {
        ctx.palette.accent
    } else {
        ctx.palette.border
    };
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_fg).bg(ctx.palette.surface))
        .style(Style::default().bg(ctx.palette.surface).fg(ctx.palette.text));
    if let Some(title) = spec.title {
        block = block.title(format!(" {title} "));
    }
    let inner = block.inner(rect);
    block.render(rect, buf);
    let list_area = render_panel_chrome(ctx, &spec, inner, buf);
    let list_area = render_detail(ctx, &spec, list_area, buf);
    render_menu_items(ctx, &spec, list_area, buf);
}

fn render_detail(
    ctx: &RenderCtx<'_>,
    spec: &MenuPanelSpec<'_>,
    mut area: Rect,
    buf: &mut Buffer,
) -> Rect {
    let Some(item) = spec.items.get(spec.selected) else {
        return area;
    };
    let Some(detail) = &item.detail else {
        return area;
    };
    if area.height < 5 || area.width < 4 {
        return area;
    }
    let height = 4.min(area.height - 2);
    area.height -= height;
    let y = area.bottom();
    draw_divider_line(ctx, Rect::new(area.x, y, area.width, 1), buf);
    let width = usize::from(area.width - 2);
    let title = Style::default()
        .fg(ctx.palette.text)
        .add_modifier(Modifier::BOLD);
    let mut lines: Vec<_> = markdown::wrap_plain(&item.label, width)
        .into_iter()
        .map(|line| Line::styled(line, title))
        .collect();
    if let Some(text) = detail
        .description
        .as_deref()
        .filter(|text| !text.trim().is_empty() && *text != item.label)
    {
        lines.push(Line::from(markdown::truncate(text, width)));
    }
    Paragraph::new(lines)
        .style(
            Style::default()
                .fg(ctx.palette.muted)
                .bg(ctx.palette.surface),
        )
        .render(
            Rect::new(area.x + 1, y + 1, area.width - 2, height - 1),
            buf,
        );
    area
}

fn render_panel_chrome(
    ctx: &mut RenderCtx<'_>,
    spec: &MenuPanelSpec<'_>,
    inner: Rect,
    buf: &mut Buffer,
) -> Rect {
    let mut area = inner;
    if let Some(action) = spec.header_action
        && area.height >= 2
    {
        draw_action_row(
            ctx,
            Rect::new(area.x, area.y, area.width, 1),
            action,
            Some("[r] "),
            buf,
        );
        area.y = area.y.saturating_add(1);
        area.height = area.height.saturating_sub(1);
        if area.height >= 2 {
            draw_divider_line(ctx, Rect::new(area.x, area.y, area.width, 1), buf);
            area.y = area.y.saturating_add(1);
            area.height = area.height.saturating_sub(1);
        }
    }
    let needed = (spec.rail_actions.len() as u16).saturating_add(1);
    if !spec.rail_actions.is_empty() && area.height > needed {
        let footer_y = area.y + area.height - needed;
        draw_divider_line(ctx, Rect::new(area.x, footer_y, area.width, 1), buf);
        for (idx, action) in spec.rail_actions.iter().enumerate() {
            let y = footer_y + 1 + idx as u16;
            draw_action_row(ctx, Rect::new(area.x, y, area.width, 1), action, None, buf);
        }
        area.height = area.height.saturating_sub(needed);
    }
    area
}

fn render_menu_items(
    ctx: &mut RenderCtx<'_>,
    spec: &MenuPanelSpec<'_>,
    inner: Rect,
    buf: &mut Buffer,
) {
    let scroll = menu_scroll(spec.items, spec.selected, usize::from(inner.height));
    let mut row = 0usize;
    let mut last_group: Option<&str> = None;
    for (idx, item) in spec.items.iter().enumerate() {
        if item.divider == MenuDivider::Before && idx > 0 {
            draw_menu_divider(ctx, inner, (row, scroll), buf);
            row += 1;
        }
        let section = item_section(item);
        if section != last_group
            && let Some(group) = section
        {
            draw_group_header(ctx, inner, (row, scroll), group, buf);
            row += 1;
            last_group = Some(group);
        }
        draw_menu_item(
            ctx,
            MenuRowCtx {
                inner,
                row,
                scroll,
                index: idx,
                selected: spec.focused_panel && idx == spec.selected,
                in_side_panel: spec.in_side_panel,
            },
            item,
            buf,
        );
        row += 1;
    }
}

fn draw_divider_line(ctx: &RenderCtx<'_>, rect: Rect, buf: &mut Buffer) {
    let line = "─".repeat(usize::from(rect.width));
    Paragraph::new(line)
        .style(Style::default().fg(ctx.palette.border).bg(ctx.palette.surface))
        .render(rect, buf);
}

fn draw_action_row(
    ctx: &mut RenderCtx<'_>,
    row_rect: Rect,
    action: &DropdownAction,
    prefix: Option<&str>,
    buf: &mut Buffer,
) {
    let glyph = icons::glyph(&action.icon);
    let hint = prefix.unwrap_or("");
    let label = markdown::truncate(
        &format!(" {hint}{glyph} {}", action.tooltip),
        usize::from(row_rect.width),
    );
    Paragraph::new(Line::from(Span::styled(
        label,
        Style::default().fg(ctx.palette.muted).bg(ctx.palette.surface),
    )))
    .style(Style::default().bg(ctx.palette.surface))
    .render(row_rect, buf);
    ctx.record_hit(HitRegion {
        id: format!("dd-action:{}", action.id),
        rect: row_rect,
        action: HitAction::TriggerDropdownAction(Box::new(action.clone())),
        focusable: false,
    });
}

struct MenuRowCtx {
    inner: Rect,
    row: usize,
    scroll: usize,
    index: usize,
    selected: bool,
    in_side_panel: bool,
}

fn menu_scroll(items: &[DropdownItem], selected: usize, view_h: usize) -> usize {
    if view_h == 0 || items.is_empty() {
        return 0;
    }
    let mut target_row = 0usize;
    let mut last_group: Option<&str> = None;
    for (idx, item) in items.iter().enumerate() {
        if item.divider == MenuDivider::Before && idx > 0 {
            target_row += 1;
        }
        let section = item_section(item);
        if section != last_group && section.is_some() {
            target_row += 1;
            last_group = section;
        }
        if idx == selected {
            break;
        }
        target_row += 1;
    }
    target_row.saturating_sub(view_h.saturating_sub(1))
}

fn draw_menu_divider(ctx: &RenderCtx<'_>, inner: Rect, pos: (usize, usize), buf: &mut Buffer) {
    let Some(y) = visible_y(inner, pos.0, pos.1) else {
        return;
    };
    let line = "─".repeat(usize::from(inner.width));
    Paragraph::new(line)
        .style(Style::default().fg(ctx.palette.border).bg(ctx.palette.surface))
        .render(Rect::new(inner.x, y, inner.width, 1), buf);
}

fn draw_group_header(
    ctx: &RenderCtx<'_>,
    inner: Rect,
    pos: (usize, usize),
    group: &str,
    buf: &mut Buffer,
) {
    let Some(y) = visible_y(inner, pos.0, pos.1) else {
        return;
    };
    let text = markdown::truncate(&format!(" {group}"), usize::from(inner.width));
    Paragraph::new(text)
        .style(
            Style::default()
                .fg(ctx.palette.muted)
                .bg(ctx.palette.surface)
                .add_modifier(Modifier::BOLD),
        )
        .render(Rect::new(inner.x, y, inner.width, 1), buf);
}

fn draw_menu_item(
    ctx: &mut RenderCtx<'_>,
    row_ctx: MenuRowCtx,
    item: &DropdownItem,
    buf: &mut Buffer,
) {
    let Some(y) = visible_y(row_ctx.inner, row_ctx.row, row_ctx.scroll) else {
        return;
    };
    let row_rect = Rect::new(row_ctx.inner.x, y, row_ctx.inner.width, 1);
    let bg = if row_ctx.selected {
        ctx.palette.hover
    } else {
        ctx.palette.surface
    };
    let fg = if item.disabled {
        ctx.palette.muted
    } else if row_ctx.selected {
        ctx.palette.accent
    } else {
        ctx.palette.tone(item.tone)
    };
    let mark = if item.active { "✓ " } else { "  " };
    let glyph = item
        .icon
        .as_deref()
        .map(|name| format!("{} ", icons::glyph(name)))
        .unwrap_or_default();
    let label = markdown::truncate(
        &format!("{mark}{glyph}{}", item.label),
        usize::from(row_rect.width),
    );
    let mut style = Style::default().fg(fg).bg(bg);
    if row_ctx.selected || item.active {
        style = style.add_modifier(Modifier::BOLD);
    }
    Paragraph::new(Line::from(Span::styled(label, style)))
        .style(Style::default().bg(bg))
        .render(row_rect, buf);
    if !item.disabled {
        ctx.record_hit(HitRegion {
            id: format!("dd-item:{}:{}", row_ctx.in_side_panel, row_ctx.index),
            rect: row_rect,
            action: HitAction::SelectDropdownItem {
                in_side_panel: row_ctx.in_side_panel,
                index: row_ctx.index,
            },
            focusable: false,
        });
    }
}

fn visible_y(inner: Rect, row: usize, scroll: usize) -> Option<u16> {
    if row < scroll {
        return None;
    }
    let rel = row - scroll;
    if rel >= usize::from(inner.height) {
        return None;
    }
    Some(inner.y + rel as u16)
}
