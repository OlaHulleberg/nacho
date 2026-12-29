use gpui::{
    App, Div, ElementId, InteractiveElement as _, ParentElement as _, ScrollHandle, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, Window, div,
};
use gpui_component::scroll::ScrollableElement as _;

use crate::trackpad::{Trackpad, Viewport};

#[derive(Clone, Default)]
struct ScrollArea {
    handle: ScrollHandle,
    trackpad: Trackpad,
}

pub(super) fn flex_scroll(
    id: SharedString,
    content: Stateful<Div>,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let id = ElementId::from(id);
    let area = window
        .use_keyed_state((id.clone(), "motion"), cx, |_, _| ScrollArea::default())
        .read(cx)
        .clone();
    area.render(id, content, window, cx)
}

impl ScrollArea {
    fn render(
        &self,
        id: ElementId,
        mut content: Stateful<Div>,
        window: &Window,
        cx: &App,
    ) -> Stateful<Div> {
        self.trackpad
            .advance(Viewport::Area(&self.handle), window, cx);
        let mut root = div()
            .id(id.clone())
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden();
        let style = content.style();
        root.style().min_size = style.min_size.clone();
        root.style().max_size = style.max_size.clone();
        root.style().flex_grow = style.flex_grow;
        root.style().flex_shrink = style.flex_shrink;
        root.style().flex_basis = style.flex_basis;
        root.style().align_self = style.align_self;
        style.max_size.height = None;

        let view = window.current_view();
        let area = self.clone();
        let trackpad = self.trackpad.clone();
        let content = content
            .flex_none()
            .h_auto()
            .min_h_full()
            .on_scroll(move |event, _, cx| {
                area.trackpad
                    .scroll(event, Viewport::Area(&area.handle), view, cx);
            });
        let viewport = div()
            .id((id, "viewport"))
            .size_full()
            .flex()
            .flex_col()
            .track_scroll(&self.handle)
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .child(content);
        root.capture_any_mouse_down(move |_, _, _| trackpad.reset())
            .child(viewport)
            .vertical_scrollbar(&self.handle)
    }
}

