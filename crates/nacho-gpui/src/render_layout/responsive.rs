mod media;

use gpui::{
    AnyElement, Edges, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, Role, SharedString, Size, StatefulInteractiveElement as _, Styled as _, Window, div,
    px,
};
use gpui_component::{h_flex, v_flex};
use nacho_contracts::ui::{CompactPane, NodeStyle, UiNode, UiViewport};

use crate::app::NachoApp;
use crate::ui_renderer::RenderCtx;

#[derive(Clone, Copy, Default)]
pub(crate) struct Viewport {
    insets: Edges<Pixels>,
    pub width: f32,
    pub height: f32,
}

impl NachoApp {
    pub(crate) fn return_to_primary_pane(&mut self, cx: &mut gpui::Context<Self>) -> bool {
        let state = &mut self.pane_state;
        if !state.viewport.single_pane() || state.primary.is_none() || state.active == state.primary
        {
            return false;
        }
        state.active.clone_from(&state.primary);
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

    fn rail(self, count: usize) -> bool {
        count >= 2
            && self.single_pane()
            && self.width >= 520.
            && self.short()
            && self.height >= 48. * count as f32 + 4.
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

#[derive(Default)]
pub struct PaneState {
    insets: Edges<Pixels>,
    pub(crate) viewport: Viewport,
    media_width: f32,
    active: Option<String>,
    primary: Option<String>,
    selection: Option<String>,
}

#[derive(Clone, Copy)]
pub(crate) struct Pane<'a> {
    key: &'a str,
    hint: &'a CompactPane,
}

fn pane(node: &UiNode) -> Option<Pane<'_>> {
    let UiNode::Box { style, .. } = node else {
        return None;
    };
    Some(Pane {
        key: style.key.as_deref()?,
        hint: style.compact_pane.as_deref()?,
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

impl PaneState {
    pub fn selected(&self) -> Option<&str> {
        self.active.as_deref()
    }

    pub(crate) fn prepare<'a>(&mut self, root: &'a UiNode, viewport: Viewport) -> Vec<Pane<'a>> {
        self.viewport = viewport;
        self.media_width = viewport.width;
        if !viewport.single_pane() {
            return Vec::new();
        }
        let mut panes = Vec::new();
        collect(root, viewport, &mut panes);
        if viewport.rail(panes.len()) {
            self.media_width -= RAIL_WIDTH;
        }
        let primary = panes.iter().find(|p| p.hint.primary_selection.is_some());
        let key = primary.map(|p| p.key);
        if self.primary.as_deref() != key {
            self.primary = key.map(str::to_owned);
        }
        let selection = primary.and_then(|p| p.hint.primary_selection.as_deref());
        if selection != self.selection.as_deref()
            || !panes.iter().any(|p| Some(p.key) == self.selected())
        {
            self.selection = selection.map(str::to_owned);
            self.active = primary.or(panes.first()).map(|p| p.key.to_owned());
        }
        panes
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
            .find(|p| p.hint.primary_selection.is_none() && Some(p.key) == self.selected())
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

const RAIL_WIDTH: f32 = 88.;

pub(crate) fn with_navigation(
    rctx: &mut RenderCtx<'_, '_>,
    content: AnyElement,
    panes: &[Pane<'_>],
) -> AnyElement {
    if panes.len() < 2 {
        return content;
    }
    let viewport = rctx.viewport();
    let rail = viewport.rail(panes.len());
    let stacked = rail || viewport.width < 118. * panes.len() as f32;
    let tabs = if rail {
        v_flex().w(px(RAIL_WIDTH)).h_full().border_r_1()
    } else {
        h_flex().w_full().border_t_1()
    };
    let tabs = tabs
        .flex_shrink_0()
        .gap(px(4.))
        .px(px(4.))
        .py(px(if viewport.tight() || viewport.short() {
            2.
        } else {
            4.
        }))
        .bg(rctx.palette.panel)
        .border_color(rctx.palette.separator())
        .children(panes.iter().map(|p| tab(rctx, *p, stacked, rail)));
    let body = div().flex_1().min_w_0().min_h_0().child(content);
    if rail {
        h_flex()
            .size_full()
            .child(tabs)
            .child(body.h_full())
            .into_any_element()
    } else {
        v_flex()
            .size_full()
            .child(body.w_full())
            .child(tabs)
            .into_any_element()
    }
}

fn tab_layout(stacked: bool, rail: bool) -> gpui::Div {
    let tab = if stacked {
        v_flex().gap(px(2.))
    } else {
        h_flex().gap(px(6.))
    };
    if rail {
        tab.w_full().h(px(52.)).flex_shrink(1.).min_h(px(44.))
    } else {
        tab.flex_1().h(px(44.))
    }
}

fn tab(rctx: &RenderCtx<'_, '_>, pane: Pane<'_>, stacked: bool, rail: bool) -> AnyElement {
    let palette = rctx.palette;
    let key = pane.key.to_owned();
    let active = rctx.app.pane_state.selected() == Some(pane.key);
    let fg = if active {
        palette.accent
    } else {
        palette.muted
    };
    let mut tab = tab_layout(stacked, rail);
    if active {
        tab = tab.bg(palette.accent_soft);
    }
    tab.id(SharedString::from(format!("pane-tab-{key}")))
        .focusable()
        .tab_stop(true)
        .role(Role::Tab)
        .aria_label(pane.hint.label.clone())
        .aria_selected(active)
        .min_w_0()
        .rounded(px(9.))
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(fg)
        .hover(move |s| s.bg(palette.hover))
        .active(move |s| s.bg(palette.pressed))
        .focus_visible(move |s| s.shadow(vec![palette.ring()]))
        .child(crate::render_controls::render_ui_icon(
            &pane.hint.icon,
            16.,
            fg,
        ))
        .child(
            div()
                .min_w_0()
                .max_w_full()
                .truncate()
                .text_size(px(12.))
                .line_height(px(16.))
                .font_weight(FontWeight::MEDIUM)
                .child(pane.hint.label.clone()),
        )
        .on_click(rctx.cx.listener(move |app, _, _, cx| {
            app.pane_state.active = Some(key.clone());
            cx.notify();
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests;
