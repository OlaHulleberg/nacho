mod content;
mod controls;
mod dropdown;
mod layout;

use nacho_contracts::ui::{UiActionTarget, UiNode, UiSnapshot};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Widget};

use crate::markdown;
use crate::state::{HitAction, HitRegion, TuiState};
use crate::theme::Palette;

pub struct PendingOverlay<'a> {
    pub id: &'a str,
    pub dim_backdrop: bool,
    pub dismiss: Option<&'a UiActionTarget>,
    pub children: &'a [UiNode],
}

pub struct RenderCtx<'a> {
    pub palette: Palette,
    pub state: &'a mut TuiState,
    pub overlays: Vec<PendingOverlay<'a>>,
    pub italic: bool,
    pub parent_bg: ratatui::style::Color,
}

impl<'a> RenderCtx<'a> {
    pub fn record_hit(&mut self, region: HitRegion) {
        self.state.hit_regions.push(region);
    }

    pub fn is_focused(&self, id: &str) -> bool {
        self.state.focused_id.as_deref() == Some(id)
    }
}

pub fn render_snapshot(
    snapshot: &UiSnapshot,
    area: Rect,
    buf: &mut Buffer,
    state: &mut TuiState,
) {
    state.begin_frame();
    let palette = Palette::from_patch(&snapshot.theme);
    fill_rect(buf, area, Style::default().bg(palette.canvas).fg(palette.text));

    let preview = snapshot
        .root
        .as_ref()
        .and_then(|root| state.pending.project(root));
    let mut ctx = RenderCtx {
        palette,
        state,
        overlays: Vec::new(),
        italic: false,
        parent_bg: palette.canvas,
    };

    if let Some(root) = preview.as_ref().or(snapshot.root.as_ref()) {
        render_node(&mut ctx, root, area, buf);
    } else {
        render_empty_root(&palette, area, buf);
    }

    let overlays = std::mem::take(&mut ctx.overlays);
    if !overlays.is_empty() {
        ctx.state.has_overlay = true;
        render_overlays(&mut ctx, &overlays, area, buf);
    }

    if let Some(popup) = ctx.state.open_dropdown.clone() {
        dropdown::render_popup(&mut ctx, &popup, area, buf);
    }

    if let Some((message, _)) = ctx.state.toast.clone() {
        render_toast(&palette, &message, area, buf);
    }

    if ctx.state.pending.waiting() && area.width > 0 && area.height > 0 {
        let glyph = crate::icons::spinner_glyph(ctx.state.spinner_frame);
        buf.set_string(
            area.right() - 1,
            area.top(),
            glyph,
            Style::default().fg(palette.accent),
        );
    }
    ctx.state.forms.end_frame();
    ctx.state.ensure_focus();
}

pub fn render_node<'a>(ctx: &mut RenderCtx<'a>, node: &'a UiNode, area: Rect, buf: &mut Buffer) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    match node {
        UiNode::WindowControls | UiNode::Spacer => {}
        UiNode::Overlay {
            id,
            dim_backdrop,
            dismiss,
            children,
        } => {
            ctx.overlays.push(PendingOverlay {
                id,
                dim_backdrop: *dim_backdrop,
                dismiss: dismiss.as_ref(),
                children,
            });
        }
        UiNode::Box { .. }
        | UiNode::Clickable { .. }
        | UiNode::Scroll { .. }
        | UiNode::SplitPane { .. }
        | UiNode::Column { .. }
        | UiNode::Row { .. }
        | UiNode::Grid { .. }
        | UiNode::Card { .. } => layout::render(ctx, node, area, buf),
        UiNode::ActionButton { .. }
        | UiNode::ListItem { .. }
        | UiNode::ToggleSwitch { .. }
        | UiNode::Collapsible { .. }
        | UiNode::TextArea { .. }
        | UiNode::TextInput { .. }
        | UiNode::Composer { .. }
        | UiNode::Dropdown { .. } => controls::render(ctx, node, area, buf),
        _ => content::render(ctx, node, area, buf),
    }
}

pub fn fill_rect(buf: &mut Buffer, area: Rect, style: Style) {
    let clipped = area.intersection(buf.area);
    for y in clipped.y..clipped.y.saturating_add(clipped.height) {
        for x in clipped.x..clipped.x.saturating_add(clipped.width) {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_style(style);
            }
        }
    }
}

fn render_empty_root(palette: &Palette, area: Rect, buf: &mut Buffer) {
    let msg = "Waiting for UI root provider...";
    let y = area.y + area.height / 2;
    let rect = Rect::new(area.x, y, area.width, 1);
    Paragraph::new(msg)
        .alignment(ratatui::layout::Alignment::Center)
        .style(Style::default().fg(palette.muted).bg(palette.canvas))
        .render(rect, buf);
}

fn render_overlays<'a>(
    ctx: &mut RenderCtx<'a>,
    overlays: &[PendingOverlay<'a>],
    area: Rect,
    buf: &mut Buffer,
) {
    for overlay in overlays {
        if overlay.dim_backdrop {
            dim_buffer(buf, area, ctx.palette.canvas);
        }
        ctx.record_hit(HitRegion {
            id: format!("overlay-bg:{}", overlay.id),
            rect: area,
            action: HitAction::DismissOverlay(overlay.id.into(), overlay.dismiss.cloned()),
            focusable: false,
        });
        let modal = centered_modal_rect(area);
        Clear.render(modal, buf);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(ratatui::widgets::BorderType::Rounded)
            .border_style(Style::default().fg(ctx.palette.accent).bg(ctx.palette.surface))
            .style(Style::default().bg(ctx.palette.surface).fg(ctx.palette.text));
        let inner = block.inner(modal);
        block.render(modal, buf);
        let prev_bg = ctx.parent_bg;
        ctx.parent_bg = ctx.palette.surface;
        layout::render_vertical_children(
            ctx,
            overlay.children,
            inner,
            layout::VerticalLayout {
                gap: 1,
                ..layout::VerticalLayout::default()
            },
            buf,
        );
        ctx.parent_bg = prev_bg;
    }
}

fn centered_modal_rect(area: Rect) -> Rect {
    let w = (area.width.saturating_mul(3) / 4).clamp(24.min(area.width), 88.min(area.width));
    let h = (area.height.saturating_mul(3) / 4).clamp(8.min(area.height), 32.min(area.height));
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

fn dim_buffer(buf: &mut Buffer, area: Rect, canvas: ratatui::style::Color) {
    let clipped = area.intersection(buf.area);
    for y in clipped.y..clipped.y.saturating_add(clipped.height) {
        for x in clipped.x..clipped.x.saturating_add(clipped.width) {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_bg(canvas);
                cell.modifier.insert(ratatui::style::Modifier::DIM);
            }
        }
    }
}

fn render_toast(palette: &Palette, message: &str, area: Rect, buf: &mut Buffer) {
    if area.width < 12 || area.height < 3 {
        return;
    }
    let max_w = area.width.saturating_sub(4).min(64);
    let text = markdown::truncate(message, usize::from(max_w.saturating_sub(4)));
    let w = (crate::measure::str_cols(&text) + 4).min(max_w);
    let rect = Rect::new(
        area.x + area.width.saturating_sub(w + 1),
        area.y + area.height.saturating_sub(3),
        w,
        3,
    );
    Clear.render(rect, buf);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(Style::default().fg(palette.accent).bg(palette.surface))
        .style(Style::default().bg(palette.surface).fg(palette.text));
    let inner = block.inner(rect);
    block.render(rect, buf);
    Paragraph::new(text)
        .style(Style::default().fg(palette.text).bg(palette.surface))
        .render(inner, buf);
}
