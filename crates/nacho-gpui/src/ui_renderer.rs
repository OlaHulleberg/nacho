use gpui::{AnyElement, Context, Hsla, IntoElement, ParentElement as _, Styled as _, Window, div};
use nacho_contracts::ui::{UiNode, UiTone};

use crate::app::NachoApp;
use crate::render_content::render_content_node;
use crate::render_controls::render_control_node;
use crate::render_layout::render_layout_node;
use crate::render_layout::responsive::{Viewport, render_drawer, with_navigation};
use crate::theme::NachoPalette;

pub struct RenderCtx<'a, 'b> {
    pub app: &'a mut NachoApp,
    pub window: &'a mut Window,
    pub cx: &'a mut Context<'b, NachoApp>,
    pub palette: NachoPalette,
    pub titlebar: crate::titlebar::Titlebar<'a>,
    pub keys: Vec<String>,
    pub hover_timestamp_ms: Option<u64>,
    pub inline_timestamp: Option<crate::render_timestamp::InlineTimestamp>,
    pub virtual_row: Option<(gpui::ListState, usize)>,
    pub layer_base: usize,
    pub overlay_depth: usize,
    pub overlays: Option<Vec<AnyElement>>,
    pub frame_now: std::time::Instant,
    pub reduce_motion: bool,
}

pub fn render_ui_root(
    app: &mut NachoApp,
    root: &UiNode,
    palette: NachoPalette,
    window: &mut Window,
    cx: &mut Context<'_, NachoApp>,
) -> (AnyElement, Vec<AnyElement>) {
    let viewport = Viewport::of(window, app);
    let panes = app.pane_state.prepare(root, viewport);
    let page = app.pane_state.active_page(&panes);
    let titlebar = crate::titlebar::Titlebar::new(
        page.unwrap_or(root),
        app.button_layout,
        app.ui.layout.use_system_titlebar.unwrap_or(false),
        window,
    );
    let reduce_motion = cx.reduce_motion();
    let mut rctx = RenderCtx {
        titlebar,
        app,
        window,
        cx,
        palette,
        keys: Vec::new(),
        hover_timestamp_ms: None,
        inline_timestamp: None,
        virtual_row: None,
        layer_base: 0,
        overlay_depth: 0,
        overlays: Some(Vec::new()),
        frame_now: std::time::Instant::now(),
        reduce_motion,
    };
    let gestures = crate::render_layout::responsive::gesture_listener(&rctx);
    let drawer = render_drawer(&mut rctx, &panes);
    let mut content = div()
        .relative()
        .size_full()
        .overflow_hidden()
        .bg(palette.canvas)
        .text_color(palette.text)
        .children(gestures)
        .child(render_node(&mut rctx, page.unwrap_or(root), "root"));
    if page.is_some()
        && let UiNode::Box { children, .. } = root
    {
        for (index, node) in children.iter().enumerate() {
            if matches!(node, UiNode::Overlay { .. }) {
                let _ = render_node(&mut rctx, node, &format!("root-layer-{index}"));
            }
        }
    }
    if !rctx.titlebar.inline() {
        content = content.children(
            rctx.titlebar
                .controls(palette, rctx.window.is_maximized())
                .into_iter()
                .map(|control| gpui::deferred(control).with_priority(crate::layers::CHROME_OFFSET)),
        );
    }
    let content = with_navigation(
        &mut rctx,
        content.children(drawer).into_any_element(),
        &panes,
    );
    rctx.app.drafts.forms.end_frame();
    (content, rctx.overlays.unwrap_or_default())
}

pub fn render_node(rctx: &mut RenderCtx<'_, '_>, node: &UiNode, path: &str) -> AnyElement {
    let preview = rctx.app.previews.project(node);
    let node = preview.as_ref().unwrap_or(node);
    match node {
        UiNode::Box { .. }
        | UiNode::Clickable { .. }
        | UiNode::Scroll { .. }
        | UiNode::Overlay { .. }
        | UiNode::SplitPane { .. }
        | UiNode::Spacer
        | UiNode::Column { .. }
        | UiNode::Row { .. }
        | UiNode::Grid { .. }
        | UiNode::Card { .. }
        | UiNode::Divider => render_layout_node(rctx, node, path),
        UiNode::Text { .. }
        | UiNode::SelectableText { .. }
        | UiNode::RichText { .. }
        | UiNode::Markdown { .. }
        | UiNode::Icon { .. }
        | UiNode::Image { .. }
        | UiNode::Avatar { .. }
        | UiNode::StatusDot { .. }
        | UiNode::Badge { .. }
        | UiNode::Code { .. }
        | UiNode::DiffView { .. }
        | UiNode::KeyValue { .. }
        | UiNode::Progress { .. }
        | UiNode::Canvas { .. }
        | UiNode::Spinner { .. }
        | UiNode::ImageGallery { .. } => render_content_node(rctx, node, path),
        UiNode::Dropdown { .. }
        | UiNode::ActionButton { .. }
        | UiNode::ListItem { .. }
        | UiNode::ToggleSwitch { .. }
        | UiNode::Collapsible { .. }
        | UiNode::TextArea { .. }
        | UiNode::TextInput { .. }
        | UiNode::Composer { .. }
        | UiNode::WindowControls => render_control_node(rctx, node, path),
    }
}

pub fn render_children(
    rctx: &mut RenderCtx<'_, '_>,
    children: &[UiNode],
    path: &str,
    tag: &str,
) -> Vec<AnyElement> {
    render_siblings(rctx, children, path, tag, None)
}

fn push_virtual_tail_keys(rctx: &mut RenderCtx<'_, '_>, children: &[UiNode]) {
    for child in children {
        if let UiNode::Scroll {
            mode: nacho_contracts::ui::ScrollMode::VirtualizedTail,
            style,
            ..
        } = child
            && let Some(key) = &style.key
        {
            rctx.keys.push(key.clone());
        }
    }
}

pub(crate) fn render_siblings(
    rctx: &mut RenderCtx<'_, '_>,
    children: &[UiNode],
    path: &str,
    tag: &str,
    remaining: Option<f32>,
) -> Vec<AnyElement> {
    let depth = rctx.keys.len();
    push_virtual_tail_keys(rctx, children);
    let viewport = rctx.viewport();
    let visibility = rctx.app.pane_state.visibility(children, viewport);
    let media = rctx.media_viewport();
    let has_session_actions = rctx.app.has_session_actions();
    let empty_session_slot = |node: &UiNode| {
        matches!(
            node,
            UiNode::Box { style, children }
                if style.session_actions == Some(true)
                    && children.is_empty()
                    && !has_session_actions
        )
    };
    let visible = |node: &UiNode| {
        !empty_session_slot(node)
            && visibility.shows(node)
            && (remaining.is_some() || media.fits(node))
    };
    let retained = rctx.app.exits.retained_for_parent(
        path,
        children,
        rctx.frame_now,
        rctx.reduce_motion,
    );
    let mut rendered = Vec::with_capacity(children.len() + retained.len());
    let mut ret_iter = retained
        .into_iter()
        .filter(|(_, _, node)| visible(node))
        .peekable();
    for (idx, child) in children.iter().enumerate() {
        while let Some((ret_idx, _, _)) = ret_iter.peek()
            && *ret_idx <= idx
        {
            if let Some((_, ret_key, ret_node)) = ret_iter.next() {
                let ret_path = format!("{path}-{tag}k:{ret_key}");
                rendered.push(rctx.render_in_pane(&ret_node, &ret_path, remaining));
            }
        }
        if !visible(child) || (matches!(child, UiNode::WindowControls) && !rctx.titlebar.inline()) {
            continue;
        }
        let child_path = crate::app::exits::child_segment(child, path, tag, idx);
        rendered.push(rctx.render_in_pane(child, &child_path, remaining));
    }
    for (_, ret_key, ret_node) in ret_iter {
        let ret_path = format!("{path}-{tag}k:{ret_key}");
        rendered.push(rctx.render_in_pane(&ret_node, &ret_path, remaining));
    }
    rctx.keys.truncate(depth);
    rendered
}

pub fn tone_fg(tone: UiTone, palette: NachoPalette) -> Hsla {
    match tone {
        UiTone::Default => palette.text,
        UiTone::Accent => palette.accent,
        UiTone::Muted => palette.muted,
        UiTone::Success => palette.active_fg,
        UiTone::Warning => palette.pending_fg,
        UiTone::Danger => palette.failed_fg,
    }
}

pub fn tone_dot_color(tone: UiTone, palette: NachoPalette) -> Hsla {
    match tone {
        UiTone::Default | UiTone::Muted => palette.muted,
        UiTone::Accent => palette.accent,
        UiTone::Success => palette.active_fg,
        UiTone::Warning => palette.pending_fg,
        UiTone::Danger => palette.failed_fg,
    }
}

pub fn tone_badge_colors(tone: UiTone, palette: NachoPalette) -> (Hsla, Hsla) {
    match tone {
        UiTone::Default => (palette.text, palette.card),
        UiTone::Accent => (palette.accent, palette.accent_soft),
        UiTone::Muted => (palette.muted, palette.panel),
        UiTone::Success => (palette.active_fg, palette.active_bg),
        UiTone::Warning => (palette.pending_fg, palette.pending_bg),
        UiTone::Danger => (palette.failed_fg, palette.failed_bg),
    }
}

pub fn tone_card_colors(tone: UiTone, palette: NachoPalette) -> (Hsla, Hsla, Hsla) {
    match tone {
        UiTone::Default => (palette.card, palette.floating_edge, palette.text),
        UiTone::Accent => (palette.accent_soft, palette.accent, palette.accent),
        UiTone::Muted => (palette.card, palette.floating_edge, palette.muted),
        UiTone::Success => (palette.active_bg, palette.active_fg, palette.active_fg),
        UiTone::Warning => (palette.pending_bg, palette.pending_fg, palette.pending_fg),
        UiTone::Danger => (palette.failed_bg, palette.failed_fg, palette.failed_fg),
    }
}
