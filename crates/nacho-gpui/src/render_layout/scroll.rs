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

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use gpui::{Context, IntoElement, Render, ScrollDelta, ScrollEvent, TestAppContext, point, px};
    use std::time::Duration;

    struct Pane(ScrollArea);

    impl Render for Pane {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let content = div()
                .id("cards")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .children((0..30).map(|_| div().h(px(40.)).flex_none()));
            div()
                .flex()
                .flex_col()
                .w(px(220.))
                .h(px(240.))
                .child(div().h(px(40.)).flex_none())
                .child(self.0.render("pane".into(), content, window, cx))
        }
    }

    #[gpui::test]
    fn flex_pane_scrolls_once_and_keeps_its_header_outside(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let area = ScrollArea::default();
        let handle = area.handle.clone();
        let (_, cx) = cx.add_window_view(|_, _| Pane(area));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(handle.bounds().size.height, px(200.));
        assert_eq!(handle.max_offset().y, px(1000.));
        let scroll = |y, delta| ScrollEvent {
            position: point(px(50.), px(y)),
            delta,
            ..Default::default()
        };
        let pixels = ScrollDelta::Pixels(point(px(0.), px(-64.)));
        cx.simulate_event(scroll(20., pixels));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(handle.offset().y, px(0.));
        cx.simulate_event(scroll(60., pixels));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(handle.offset().y < px(0.) && handle.offset().y > px(-64.));
        cx.background_executor
            .advance_clock(Duration::from_millis(32));
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        assert_eq!(handle.offset().y, px(-64.));
        cx.simulate_event(scroll(60., ScrollDelta::Lines(point(0., -1.))));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(handle.offset().y < px(-64.));
    }
}
