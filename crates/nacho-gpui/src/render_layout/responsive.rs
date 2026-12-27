mod gestures;
mod interaction;
mod media;
mod navigation;

pub(crate) use interaction::gesture_listener;
pub(crate) use navigation::{render_drawer, with_navigation};

use gpui::{
    AnyElement, Edges, IntoElement, Pixels, Size, StatefulInteractiveElement as _, Styled as _,
    Window, div, px,
};
use nacho_contracts::ui::{
    CompactPane, CompactPlacement, NodeStyle, UiActionReq, UiNode, UiViewport,
};

use crate::app::NachoApp;
use crate::ui_renderer::RenderCtx;

#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct Viewport {
    insets: Edges<Pixels>,
    pub width: f32,
    pub height: f32,
}

impl NachoApp {
    pub(crate) fn navigate_panes(
        &mut self,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) -> bool {
        if !self.pane_state.viewport.single_pane() {
            let mut panes = Vec::new();
            if let Some(root) = self.ui_root.as_deref() {
                collect(root, self.pane_state.viewport, &mut panes);
            }
            let request = panes
                .iter()
                .find(|p| p.hint.primary_selection.is_some())
                .and_then(|p| back_request(p.key, p.hint));
            return self.dispatch_pane_back(request, cx);
        }
        if self.return_to_primary_pane(window, cx) {
            return true;
        }
        if self.pane_state.restore_drawer() {
            cx.notify();
            return true;
        }
        false
    }

    fn dispatch_pane_back(
        &mut self,
        request: Option<UiActionReq>,
        cx: &mut gpui::Context<Self>,
    ) -> bool {
        let Some(req) = request else {
            return false;
        };
        if !self.pending_actions.contains(&req.surface_id) {
            self.dispatch_ui_action(req, cx);
        }
        true
    }

    pub(crate) fn return_to_primary_pane(
        &mut self,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) -> bool {
        let state = &mut self.pane_state;
        if !state.viewport.single_pane() {
            return false;
        }
        if state.active == state.primary || state.primary.is_none() {
            return self.dispatch_pane_back(self.pane_state.back_request(), cx);
        }
        state.close();
        if !state.drawer.mounted {
            self.focus_handle.focus(window, cx);
        }
        cx.notify();
        true
    }

    pub fn set_viewport_insets(&mut self, insets: Edges<Pixels>, cx: &mut gpui::Context<Self>) {
        if self.pane_state.insets != insets {
            self.pane_state.insets = insets;
            cx.notify();
        }
    }
}

impl RenderCtx<'_, '_> {
    pub(crate) fn media_viewport(&self) -> Viewport {
        Viewport {
            width: self.app.pane_state.media_width,
            ..self.viewport()
        }
    }

    pub(crate) fn viewport(&self) -> Viewport {
        self.app.pane_state.viewport
    }
}

impl Viewport {
    pub fn of(window: &Window, app: &NachoApp) -> Self {
        Self::from_window(window, app.pane_state.insets)
    }

    pub fn from_window(window: &Window, padding: Edges<Pixels>) -> Self {
        let visible = window.fully_visible_bounds();
        let size = window.viewport_size();
        let insets = Edges {
            top: padding.top.max(visible.top()),
            left: padding.left.max(visible.left()),
            right: padding.right.max(size.width - visible.right()),
            bottom: padding.bottom.max(size.height - visible.bottom()),
        };
        Self::inset(size, insets)
    }

    fn inset(size: Size<Pixels>, insets: Edges<Pixels>) -> Self {
        Self {
            insets,
            width: f32::from(size.width - insets.left - insets.right).max(0.),
            height: f32::from(size.height - insets.top - insets.bottom).max(0.),
        }
    }

    pub fn popup_margin(self) -> Edges<Pixels> {
        self.insets.map(|edge| *edge + px(10.))
    }

    pub fn popup_origin(self) -> Option<gpui::Point<Pixels>> {
        (self.short() || self.insets.bottom > px(60.)).then(|| {
            gpui::point(
                self.insets.left + px(self.width * 0.5),
                self.insets.top + px(10.),
            )
        })
    }

    pub(crate) fn breakpoint(self) -> UiViewport {
        if self.width < 600. {
            UiViewport::Compact
        } else if self.width < 960. {
            UiViewport::Medium
        } else {
            UiViewport::Wide
        }
    }

    pub fn single_pane(self) -> bool {
        !matches!(self.breakpoint(), UiViewport::Wide)
    }

    pub fn tight(self) -> bool {
        self.breakpoint() == UiViewport::Compact
    }

    pub fn button_size(self) -> Pixels {
        px(if self.tight() {
            40.
        } else {
            crate::render_controls::BUTTON_SIZE
        })
    }

    pub fn short(self) -> bool {
        self.height < 480.
    }

    pub fn fit_box(self, mut el: gpui::Div, style: &NodeStyle) -> gpui::Div {
        if self.single_pane() && style.compact_pane.is_some() {
            el = el.flex_1().w_full().min_h_0();
        } else if style.position.is_none()
            && style
                .width
                .is_some_and(|w| f32::from(w) > self.popup_width())
        {
            let limit = style
                .max_width
                .map_or(self.popup_width(), |w| f32::from(w).min(self.popup_width()));
            el = el.max_w(px(limit));
        }
        if self.tight()
            && style.padding_x.is_some_and(|p| p > 10)
            && !style
                .media
                .iter()
                .any(|r| r.padding_x.is_some() && self.matches(r))
        {
            el = el.px(px(10.));
        }
        if self.short()
            && style.padding_y.is_some_and(|p| p > 6)
            && !style
                .media
                .iter()
                .any(|r| r.padding_y.is_some() && self.matches(r))
        {
            el = el.py(px(6.));
        }
        el
    }

    pub fn compact_fade(self, style: &NodeStyle, canvas: gpui::Hsla) -> Option<AnyElement> {
        let opacity = style.compact_fade_left.filter(|_| self.tight())?;
        let tint = canvas.opacity(f32::from(opacity.min(100)) / 100.);
        let gradient = gpui::linear_gradient(
            90.,
            gpui::linear_color_stop(tint, 0.40),
            gpui::linear_color_stop(canvas.opacity(0.), 0.80),
        );
        Some(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .w(px(self.width))
                .max_w_full()
                .bg(gradient)
                .into_any_element(),
        )
    }

    pub fn sheet_top(self) -> f32 {
        if self.tight() || self.short() {
            10.
        } else {
            (self.height * 0.1).min(80.)
        }
    }

    pub fn stack_menu(self) -> bool {
        self.popup_width() < 680.
    }

    pub fn popup_width(self) -> f32 {
        (self.width - 20.).max(1.)
    }

    pub fn fit_sheet(self, el: gpui::Stateful<gpui::Div>) -> gpui::Stateful<gpui::Div> {
        if !self.single_pane() && !self.short() {
            return el;
        }
        el.min_w_0()
            .max_w(px(self.popup_width()))
            .max_h(px((self.height - self.sheet_top() - 10.).max(1.)))
            .overflow_y_scroll()
    }

    pub fn columns(self, requested: u8) -> u16 {
        let count = u16::from(requested.max(1));
        if self.tight() {
            1
        } else if self.single_pane() {
            count.min(2)
        } else {
            count
        }
    }
}

type SessionAction = Box<dyn Fn(crate::theme::NachoPalette) -> AnyElement>;

#[derive(Default)]
pub struct PaneState {
    insets: Edges<Pixels>,
    pub(crate) viewport: Viewport,
    media_width: f32,
    routes: Vec<(String, CompactPane)>,
    drawer: gestures::Drawer,
    system_gestures: Edges<Pixels>,
    pub(crate) overlay_visible: bool,
    horizontal_child: bool,
    touch_start: Option<std::time::Instant>,
    active: Option<String>,
    primary: Option<String>,
    selection: Option<String>,
    drawer_origin: Option<String>,
    pub(crate) session_actions: Vec<SessionAction>,
}

#[derive(Clone, Copy)]
pub(crate) struct Pane<'a> {
    key: &'a str,
    hint: &'a CompactPane,
    node: &'a UiNode,
}

fn pane(node: &UiNode) -> Option<Pane<'_>> {
    let UiNode::Box { style, .. } = node else {
        return None;
    };
    Some(Pane {
        key: style.key.as_deref()?,
        hint: style.compact_pane.as_deref()?,
        node,
    })
}

fn collect<'a>(node: &'a UiNode, viewport: Viewport, panes: &mut Vec<Pane<'a>>) {
    if !viewport.fits(node) {
        return;
    }
    let UiNode::Box { children, .. } = node else {
        return;
    };
    if let Some(pane) = pane(node) {
        panes.push(pane);
        if pane.hint.primary_selection.is_none() {
            return;
        }
    }
    for child in children {
        collect(child, viewport, panes);
    }
}

fn back_request(key: &str, hint: &CompactPane) -> Option<UiActionReq> {
    let target = hint.back.as_ref()?;
    Some(UiActionReq {
        surface_id: format!("pane-back-{key}"),
        plugin_id: target.plugin_id.clone(),
        service: target.service.clone(),
        action_id: target.action_id.clone(),
        payload: target.payload.clone(),
    })
}

impl PaneState {
    pub fn selected(&self) -> Option<&str> {
        self.active.as_deref()
    }

    fn close(&mut self) {
        if self.active == self.drawer_origin {
            self.drawer_origin = None;
        }
        self.active.clone_from(&self.primary);
        if self.drawer.mounted || self.drawer.dragging() {
            self.drawer
                .settle(false, 0., std::time::Instant::now(), self.drawer_width());
        }
    }

    pub(crate) fn available(
        &self,
        service: &str,
        action: &str,
        payload: &serde_json::Value,
    ) -> bool {
        service != "client.pane"
            || action != "open"
            || payload
                .get("key")
                .and_then(|v| v.as_str())
                .is_some_and(|key| self.has_route(key))
    }

    fn has_route(&self, key: &str) -> bool {
        self.routes.iter().any(|(name, _)| name == key)
    }

    fn current(&self) -> Option<&CompactPane> {
        let name = self.selected()?;
        self.routes
            .iter()
            .find(|(key, _)| name == key)
            .map(|(_, hint)| hint)
    }

    fn back_request(&self) -> Option<UiActionReq> {
        back_request(self.selected()?, self.current()?)
    }

    fn restore_drawer(&mut self) -> bool {
        let Some(key) = self.drawer_origin.clone() else {
            return false;
        };
        self.open(&key);
        self.selected() == Some(&key)
    }

    fn open(&mut self, key: &str) {
        if self.selected() != Some(key) && self.has_route(key) {
            self.active = Some(key.to_owned());
            if self.drawer_selected() {
                self.drawer
                    .settle(true, 0., std::time::Instant::now(), self.drawer_width());
            } else {
                self.drawer = Default::default();
            }
        }
    }

    pub(crate) fn handle_action(&mut self, req: &UiActionReq) -> bool {
        if req.service == "client.pane" {
            match req.action_id.as_str() {
                "open" => {
                    if let Some(key) = req.payload.get("key").and_then(|v| v.as_str()) {
                        self.open(key);
                    }
                }
                "close" => self.close(),
                _ => {}
            }
            return true;
        }
        if let Some(pane) = self.current()
            && pane
                .dismiss_on
                .iter()
                .any(|a| a.service == req.service && a.action_id == req.action_id)
        {
            if pane.placement == Some(CompactPlacement::Drawer) {
                self.drawer_origin = self.active.take();
            }
            self.close();
        }
        false
    }

    pub(crate) fn prepare<'a>(&mut self, root: &'a UiNode, viewport: Viewport) -> Vec<Pane<'a>> {
        self.viewport = viewport;
        self.media_width = viewport.width;
        if !viewport.single_pane() {
            self.routes.clear();
            self.drawer = Default::default();
            return Vec::new();
        }
        let was_drawer = self.drawer_selected();
        let mut panes = Vec::new();
        collect(root, viewport, &mut panes);
        if self.routes.len() != panes.len()
            || !self
                .routes
                .iter()
                .zip(&panes)
                .all(|((key, hint), pane)| key == pane.key && hint == pane.hint)
        {
            self.routes = panes
                .iter()
                .map(|pane| (pane.key.to_owned(), pane.hint.clone()))
                .collect();
        }
        self.sync_selection(&panes);
        if !was_drawer && self.drawer_selected() {
            self.drawer
                .settle(true, 0., std::time::Instant::now(), self.drawer_width());
        } else if was_drawer && !self.drawer_selected() {
            self.drawer = Default::default();
        }
        panes
    }

    fn sync_selection(&mut self, panes: &[Pane<'_>]) {
        let primary = panes.iter().find(|p| p.hint.primary_selection.is_some());
        let key = primary.map(|p| p.key);
        if self.primary.as_deref() != key {
            self.primary = key.map(str::to_owned);
        }
        let selection = primary.and_then(|p| p.hint.primary_selection.as_deref());
        if let Some(origin) = self.drawer_origin.as_deref()
            && !panes
                .iter()
                .any(|p| p.key == origin && p.hint.placement == Some(CompactPlacement::Drawer))
        {
            self.drawer_origin = None;
        }
        if selection != self.selection.as_deref()
            || !panes.iter().any(|p| Some(p.key) == self.selected())
        {
            self.selection = selection.map(str::to_owned);
            if self.drawer_origin.is_some() && self.active == self.drawer_origin {
                self.drawer_origin = None;
                return;
            }
            if primary.is_none_or(|p| p.hint.back.is_some()) {
                self.drawer_origin = None;
            }
            self.active = primary.or(panes.first()).map(|p| p.key.to_owned());
        }
    }

    pub(crate) fn active_page<'a>(&self, panes: &[Pane<'a>]) -> Option<&'a UiNode> {
        panes
            .iter()
            .find(|pane| {
                pane.hint.placement == Some(CompactPlacement::Page)
                    && Some(pane.key) == self.selected()
            })
            .map(|pane| pane.node)
    }

    pub(crate) fn visibility<'a>(
        &self,
        children: &'a [UiNode],
        viewport: Viewport,
    ) -> Visibility<'a> {
        if !viewport.single_pane() || self.active.is_none() {
            return Visibility::All;
        }
        children
            .iter()
            .filter_map(pane)
            .find(|p| {
                p.hint.primary_selection.is_none()
                    && (p.hint.placement != Some(CompactPlacement::Drawer)
                        || self.primary.is_none())
                    && Some(p.key) == self.selected()
            })
            .map_or(Visibility::Primary, |p| Visibility::Only(p.key))
    }
}

pub(crate) enum Visibility<'a> {
    All,
    Primary,
    Only(&'a str),
}

impl Visibility<'_> {
    pub fn shows(&self, node: &UiNode) -> bool {
        match self {
            Self::All => true,
            Self::Primary => pane(node).is_none_or(|p| p.hint.primary_selection.is_some()),
            Self::Only(key) => {
                matches!(node, UiNode::Overlay { .. }) || pane(node).is_some_and(|p| p.key == *key)
            }
        }
    }
}

#[cfg(test)]
mod tests;
