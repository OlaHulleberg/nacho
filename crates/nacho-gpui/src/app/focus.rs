use super::NachoApp;
use gpui::{
    App, Context, FocusHandle, InteractiveElement as _, KeystrokeEvent, Styled as _, Window, div,
};
use nacho_contracts::ui::{UiActionReq, UiActionTarget};

#[derive(Clone)]
pub struct Layer {
    id: String,
    pub dismiss: Option<UiActionReq>,
    opener: Option<FocusHandle>,
    pub scope: FocusHandle,
    pub start: FocusHandle,
    end: FocusHandle,
}

impl Layer {
    pub fn boundary(&self, last: bool) -> gpui::Div {
        div()
            .absolute()
            .size(gpui::px(1.))
            .track_focus(if last { &self.end } else { &self.start })
    }

    fn step(&self, reverse: bool, window: &mut Window, cx: &mut App) {
        if !self.scope.contains_focused(window, cx) {
            window.focus(if reverse { &self.end } else { &self.start }, cx);
        }
        if reverse {
            window.focus_prev(cx);
            if self.start.is_focused(window) || !self.scope.contains_focused(window, cx) {
                window.focus(&self.end, cx);
                window.focus_prev(cx);
            }
        } else {
            window.focus_next(cx);
            if self.end.is_focused(window) || !self.scope.contains_focused(window, cx) {
                window.focus(&self.start, cx);
                window.focus_next(cx);
            }
        }
        if self.start.is_focused(window)
            || self.end.is_focused(window)
            || !self.scope.contains_focused(window, cx)
        {
            window.focus(&self.scope, cx);
        }
    }
}

#[derive(Default)]
pub struct Layers {
    stack: Vec<Layer>,
    depth: usize,
}

impl Layers {
    pub fn dismissal(&self) -> Option<UiActionReq> {
        self.stack.last()?.dismiss.clone()
    }

    pub fn mount(
        &mut self,
        id: &str,
        target: Option<&UiActionTarget>,
        window: &Window,
        cx: &App,
    ) -> (Layer, bool) {
        let dismiss = target.map(|t| UiActionReq {
            surface_id: id.to_owned(),
            plugin_id: t.plugin_id.clone(),
            service: t.service.clone(),
            action_id: t.action_id.clone(),
            payload: t.payload.clone(),
        });
        let index = self.depth;
        self.depth += 1;
        if let Some(layer) = self.stack.get_mut(index).filter(|layer| layer.id == id) {
            layer.dismiss = dismiss;
            return (layer.clone(), false);
        }
        let opener = self
            .stack
            .get(index)
            .map_or_else(|| window.focused(cx), |layer| layer.opener.clone());
        self.stack.truncate(index);
        let layer = Layer {
            id: id.to_owned(),
            dismiss,
            opener,
            scope: cx.focus_handle(),
            start: cx.focus_handle().tab_stop(true),
            end: cx.focus_handle().tab_stop(true),
        };
        self.stack.push(layer.clone());
        (layer, true)
    }

    pub fn finish(&mut self, window: &mut Window, root: &FocusHandle) {
        let depth = std::mem::take(&mut self.depth);
        let removed = self.stack.drain(depth..).next();
        let top = self.stack.last().cloned();
        if let Some(layer) = removed {
            let root = root.clone();
            window.on_next_frame(move |window, cx| {
                if let Some(opener) = layer.opener.filter(|h| h.is_rendered(window)) {
                    window.focus(&opener, cx);
                } else if let Some(layer) = top {
                    layer.step(false, window, cx);
                } else {
                    window.focus(&root, cx);
                    window.focus_next(cx);
                }
            });
        } else if let Some(layer) = top
            && layer.start.is_focused(window)
        {
            window.on_next_frame(move |window, cx| {
                if layer.start.is_focused(window) {
                    layer.step(false, window, cx);
                }
            });
        }
    }
}

impl NachoApp {
    pub(super) fn capture_key(
        &mut self,
        event: &KeystrokeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.focus_handle.is_rendered(window) {
            return;
        }
        self.activity.reset();
        cx.notify();
        if self.lightbox.is_some() && event.keystroke.key != "tab" {
            self.lightbox_key(event, window, cx);
            return;
        }
        if self.lightbox.is_none() && self.suggest_popup.is_some() {
            return;
        }
        if event.keystroke.key.eq_ignore_ascii_case("tab")
            && !event.keystroke.modifiers.shift
            && !event.keystroke.modifiers.control
            && !event.keystroke.modifiers.alt
            && !event.keystroke.modifiers.platform
            && self.dispatch_composer_binding("Tab", window, cx)
        {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if self.dropdown.id.is_some() {
            if event.keystroke.key != "tab" {
                return;
            }
            self.close_dropdown(cx);
        }
        if let Some(layer) = self.layers.stack.last()
            && event.keystroke.key == "tab"
        {
            layer.step(event.keystroke.modifiers.shift, window, cx);
            window.prevent_default();
            cx.stop_propagation();
        }
    }
}
