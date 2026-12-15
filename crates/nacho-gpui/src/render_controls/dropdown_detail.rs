use gpui::{
    AnyElement, FontWeight, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _,
    ScrollHandle, Styled as _, div, px,
};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{h_flex, v_flex};
use nacho_contracts::ui::{DropdownItem, DropdownItemDetail};

use super::buttons::render_ui_icon;
use super::dropdown::DROPDOWN_VISIBLE_LIMIT;
use super::dropdown_list::dropdown_item_req;
use crate::theme::NachoPalette;
use crate::ui_renderer::RenderCtx;

#[derive(Default)]
pub(crate) struct DropdownCursor {
    pub id: Option<String>,
    pub scroll: ScrollHandle,
    pub reveal: bool,
    pub preview: bool,
}

impl DropdownCursor {
    pub fn reset(&mut self) {
        *self = Self {
            reveal: true,
            ..Self::default()
        };
    }

    pub fn resolve(&mut self, items: &[&DropdownItem]) -> Option<usize> {
        let visible = &items[..items.len().min(DROPDOWN_VISIBLE_LIMIT)];
        if !visible.iter().any(|item| item.detail.is_some()) {
            self.id = None;
            return None;
        }
        let index = visible
            .iter()
            .position(|item| Some(&item.id) == self.id.as_ref())
            .or_else(|| visible.iter().position(|item| item.active))
            .unwrap_or(0);
        self.id = Some(visible[index].id.clone());
        Some(index)
    }
}

pub(super) fn with_detail(
    rctx: &mut RenderCtx<'_, '_>,
    content: AnyElement,
    items: &[&DropdownItem],
    index: Option<usize>,
    above: bool,
) -> AnyElement {
    let Some(index) = index else {
        return content;
    };
    let item = items[index];
    let count = items.len().min(DROPDOWN_VISIBLE_LIMIT);
    let next = items[(index + 1) % count].id.clone();
    let prev = items[(index + count - 1) % count].id.clone();
    let req = (!item.disabled).then(|| dropdown_item_req(item));
    let mut body = v_flex().w_full().capture_key_down(rctx.cx.listener(
        move |this, event: &KeyDownEvent, window, cx| {
            let cursor = &mut this.dropdown.cursor;
            match event.keystroke.key.as_str() {
                "down" => cursor.id = Some(next.clone()),
                "up" => cursor.id = Some(prev.clone()),
                "enter" => {
                    if let Some(req) = &req {
                        this.close_dropdown(cx);
                        this.dispatch_ui_action(req.clone(), cx);
                    }
                }
                "escape" => this.close_dropdown(cx),
                _ => return,
            }
            this.dropdown.cursor.reveal = true;
            this.dropdown.cursor.preview = true;
            window.prevent_default();
            cx.stop_propagation();
            cx.notify();
        },
    ));
    if let Some(focus) = &rctx.app.dropdown.focus {
        body = body.track_focus(focus);
    }
    let detail = item
        .detail
        .as_ref()
        .filter(|_| rctx.app.dropdown.cursor.preview)
        .map(|data| detail_line(item, data, rctx.palette, above));
    if above {
        body.children(detail).child(content).into_any_element()
    } else {
        body.child(content).children(detail).into_any_element()
    }
}

fn detail_line(
    item: &DropdownItem,
    detail: &DropdownItemDetail,
    palette: NachoPalette,
    above: bool,
) -> AnyElement {
    let mut line = h_flex()
        .w_full()
        .items_center()
        .gap_2()
        .px_3()
        .py_2()
        .bg(palette.panel)
        .line_height(px(18.));
    if let Some(icon) = item.icon.as_deref() {
        line = line.child(render_ui_icon(icon, 13., palette.accent));
    }
    line = line.child(
        div()
            .min_w_0()
            .flex_1()
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette.text)
            .child(item.label.clone()),
    );
    if let Some(text) = detail
        .description
        .as_deref()
        .filter(|text| !text.trim().is_empty() && *text != item.label)
    {
        line = line.child(
            div()
                .max_w(gpui::relative(0.4))
                .min_w_0()
                .truncate()
                .text_size(px(11.))
                .text_color(palette.muted)
                .child(text.to_owned()),
        );
    }
    let line = if above {
        line.border_b_1()
    } else {
        line.border_t_1()
    };
    line.border_color(palette.hairline_soft)
        .max_h(px(120.))
        .overflow_y_scrollbar()
        .id(gpui::SharedString::from(format!("dd-detail-{}", item.id)))
        .into_any_element()
}
