use std::sync::Arc;

use gpui::{
    AnyElement, Context, FollowMode, IntoElement, ListAlignment, ListState, ParentElement as _,
    Styled as _, Window, div, list, px,
};
use gpui_component::scroll::ScrollableElement as _;
use nacho_contracts::ui::{Axis, NodeStyle, UiNode};

use crate::app::NachoApp;
use crate::theme::NachoPalette;
use crate::ui_renderer::{RenderCtx, render_node};

#[derive(Clone, PartialEq)]
pub struct ChatListRow {
    pub node: UiNode,
    pub gap_above: u16,
    pub animate: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ChatListMetrics {
    pub max_width: u16,
    pub pad_x: u16,
    pub pad_y: u16,
}

#[derive(Clone, PartialEq)]
pub struct ChatListData {
    pub rows: Arc<Vec<ChatListRow>>,
    pub metrics: ChatListMetrics,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChatSyncOutcome {
    Unchanged,
    Updated,
    Reset,
}

pub fn new_chat_list_state() -> ListState {
    let state = ListState::new(0, ListAlignment::Top, px(280.));
    state.set_follow_mode(FollowMode::Tail);
    state
}

pub fn take_chat_list(root: &mut UiNode) -> Option<ChatListData> {
    let (style, children) = find_chat_scroll_mut(root)?;
    let taken = std::mem::take(children);
    Some(build_chat_list_data_owned(style, taken))
}

pub fn build_chat_list_data(style: &NodeStyle, children: &[UiNode]) -> ChatListData {
    build_chat_list_data_owned(style, children.to_vec())
}

fn build_chat_list_data_owned(style: &NodeStyle, children: Vec<UiNode>) -> ChatListData {
    let pad_x = style.padding_x.unwrap_or(24);
    let pad_y = style.padding_y.unwrap_or(24).max(24);
    let (turns, max_width, turn_gap) = unwrap_centered_owned(children);
    let mut rows = Vec::with_capacity(turns.len());
    for (turn_idx, turn) in turns.into_iter().enumerate() {
        let first_gap = if turn_idx == 0 { 0 } else { turn_gap };
        push_turn_rows_owned(turn, first_gap, &mut rows);
    }
    ChatListData {
        rows: Arc::new(rows),
        metrics: ChatListMetrics {
            max_width,
            pad_x,
            pad_y,
        },
    }
}

pub fn sync_chat_list_state(
    prev: Option<&ChatListData>,
    next: Option<&ChatListData>,
    state: &ListState,
) -> ChatSyncOutcome {
    let Some(next) = next else {
        if prev.is_some() {
            state.reset(0);
            state.set_follow_mode(FollowMode::Tail);
            return ChatSyncOutcome::Reset;
        }
        return ChatSyncOutcome::Unchanged;
    };
    let next_len = next.rows.len();
    let Some(prev) = prev else {
        state.reset(next_len);
        state.set_follow_mode(FollowMode::Tail);
        state.scroll_to_end();
        return ChatSyncOutcome::Reset;
    };
    let prev_len = prev.rows.len();
    let first_diff = prev
        .rows
        .iter()
        .zip(next.rows.iter())
        .position(|(a, b)| a != b)
        .unwrap_or_else(|| prev_len.min(next_len));
    if first_diff == 0 && prev_len > 0 {
        state.reset(next_len);
        state.set_follow_mode(FollowMode::Tail);
        state.scroll_to_end();
        return ChatSyncOutcome::Reset;
    }
    if first_diff < prev_len || next_len != prev_len {
        state.splice(first_diff..prev_len, next_len - first_diff);
        if state.is_following_tail() {
            state.scroll_to_end();
        }
        return ChatSyncOutcome::Updated;
    }
    if prev.metrics != next.metrics {
        return ChatSyncOutcome::Updated;
    }
    ChatSyncOutcome::Unchanged
}

pub fn render_virtual_chat_scroll(
    rctx: &mut RenderCtx<'_, '_>,
    style: &NodeStyle,
    children: &[UiNode],
) -> AnyElement {
    let data = rctx
        .app
        .chat_list
        .clone()
        .unwrap_or_else(|| build_chat_list_data(style, children));
    let list_state = rctx.app.chat_list_state.clone();
    if list_state.item_count() != data.rows.len() {
        list_state.reset(data.rows.len());
        list_state.set_follow_mode(FollowMode::Tail);
        list_state.scroll_to_end();
    }
    let view = rctx.cx.entity().clone();
    let palette = rctx.palette;
    let rows = Arc::clone(&data.rows);
    let metrics = data.metrics;
    let total = rows.len();

    let list_el = list(list_state.clone(), move |ix, window, cx| {
        let Some(row) = rows.get(ix) else {
            return div().into_any_element();
        };
        let spec = RowRenderSpec {
            row,
            ix,
            total,
            metrics,
            palette,
        };
        view.update(cx, |this, cx| render_chat_row(this, &spec, window, cx))
    })
    .size_full();

    div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .w_full()
        .min_h_0()
        .min_w_0()
        .overflow_hidden()
        .child(list_el)
        .vertical_scrollbar(&list_state)
        .into_any_element()
}

struct RowRenderSpec<'a> {
    row: &'a ChatListRow,
    ix: usize,
    total: usize,
    metrics: ChatListMetrics,
    palette: NachoPalette,
}

fn render_chat_row(
    app: &mut NachoApp,
    spec: &RowRenderSpec<'_>,
    window: &mut Window,
    cx: &mut Context<'_, NachoApp>,
) -> AnyElement {
    let mut rctx = RenderCtx {
        app,
        window,
        cx,
        palette: spec.palette,
        suppress_animations: !spec.row.animate,
    };
    let row_path = format!("chat-row-{}", spec.ix);
    let content = render_node(&mut rctx, &spec.row.node, &row_path);
    let top_pad = if spec.ix == 0 {
        f32::from(spec.metrics.pad_y)
    } else {
        f32::from(spec.row.gap_above)
    };
    let bottom_pad = if spec.ix + 1 == spec.total {
        f32::from(spec.metrics.pad_y)
    } else {
        0.0
    };
    div()
        .w_full()
        .px(px(f32::from(spec.metrics.pad_x)))
        .pt(px(top_pad))
        .pb(px(bottom_pad))
        .child(
            div()
                .w_full()
                .max_w(px(f32::from(spec.metrics.max_width)))
                .mx_auto()
                .min_w_0()
                .child(content),
        )
        .into_any_element()
}

fn unwrap_centered_owned(mut children: Vec<UiNode>) -> (Vec<UiNode>, u16, u16) {
    if children.len() == 1
        && let Some(UiNode::Box { style, .. }) = children.first()
        && style.center_x
        && let Some(UiNode::Box {
            style,
            children: inner,
        }) = children.pop()
    {
        return (
            inner,
            style.max_width.unwrap_or(736),
            style.gap.unwrap_or(18),
        );
    }
    (children, 736, 18)
}

fn push_turn_rows_owned(turn: UiNode, first_gap: u16, out: &mut Vec<ChatListRow>) {
    if let UiNode::Box { style, children } = turn {
        if is_flattenable_turn_box(&style) && !children.is_empty() {
            let item_gap = style.gap.unwrap_or(6);
            for (idx, item) in children.into_iter().enumerate() {
                let gap_above = if idx == 0 { first_gap } else { item_gap };
                let animate = is_live_node(&item);
                out.push(ChatListRow {
                    node: item,
                    gap_above,
                    animate,
                });
            }
            return;
        }
        let wrapped = UiNode::Box { style, children };
        let animate = is_live_node(&wrapped);
        out.push(ChatListRow {
            node: wrapped,
            gap_above: first_gap,
            animate,
        });
        return;
    }
    let animate = is_live_node(&turn);
    out.push(ChatListRow {
        node: turn,
        gap_above: first_gap,
        animate,
    });
}

fn is_flattenable_turn_box(style: &NodeStyle) -> bool {
    style.axis == Axis::Vertical
        && style.bg.is_none()
        && style.border.is_none()
        && style.hover_group.is_none()
        && style.reveal_on_hover_group.is_none()
        && style.animation.is_none()
        && style.padding_x.is_none()
        && style.padding_y.is_none()
}

fn is_live_node(node: &UiNode) -> bool {
    match node {
        UiNode::Spinner { .. } => true,
        UiNode::Collapsible { id, .. } => id == "exec-live-stream",
        UiNode::Box { style, .. } => style.hover_group.as_deref() == Some("assistant-live-stream"),
        _ => false,
    }
}

fn find_chat_scroll_mut(node: &mut UiNode) -> Option<(&NodeStyle, &mut Vec<UiNode>)> {
    match node {
        UiNode::Scroll {
            id,
            style,
            children,
        } => {
            if id == "chat-scroll" {
                return Some((style, children));
            }
            for child in children {
                if let Some(found) = find_chat_scroll_mut(child) {
                    return Some(found);
                }
            }
            None
        }
        UiNode::Box { children, .. }
        | UiNode::Clickable { children, .. }
        | UiNode::Column { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Grid { children, .. }
        | UiNode::Card { children, .. } => {
            for child in children {
                if let Some(found) = find_chat_scroll_mut(child) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use nacho_contracts::ui::UiTone;

    use super::*;

    fn markdown_box(id: &str) -> UiNode {
        UiNode::Box {
            style: NodeStyle {
                axis: Axis::Vertical,
                gap: Some(2),
                hover_group: Some(id.to_owned()),
                ..NodeStyle::default()
            },
            children: vec![UiNode::Markdown {
                id: id.to_owned(),
                content: format!("hello {id}"),
            }],
        }
    }

    fn sample_chat(turns: Vec<UiNode>) -> UiNode {
        UiNode::Scroll {
            id: "chat-scroll".to_owned(),
            style: NodeStyle {
                axis: Axis::Vertical,
                padding_x: Some(24),
                padding_y: Some(24),
                ..NodeStyle::default()
            },
            children: vec![UiNode::Box {
                style: NodeStyle {
                    axis: Axis::Vertical,
                    gap: Some(18),
                    max_width: Some(736),
                    center_x: true,
                    ..NodeStyle::default()
                },
                children: turns,
            }],
        }
    }

    #[test]
    fn flattens_assistant_turn_boxes_with_preserved_gaps_and_live_flags() {
        let user = markdown_box("msg-1");
        let assistant_turn = UiNode::Box {
            style: NodeStyle {
                axis: Axis::Vertical,
                gap: Some(6),
                ..NodeStyle::default()
            },
            children: vec![
                markdown_box("msg-2"),
                UiNode::Collapsible {
                    id: "tool-1".to_owned(),
                    title: "Run".to_owned(),
                    subtitle: None,
                    trailing: Some("ok".to_owned()),
                    icon: None,
                    tone: UiTone::Default,
                    default_open: false,
                    children: Vec::new(),
                },
                markdown_box("assistant-live-stream"),
                UiNode::Spinner {
                    label: Some("Thinking...".to_owned()),
                    size: Some(20),
                },
            ],
        };
        let mut tree = sample_chat(vec![user, assistant_turn]);
        let data = take_chat_list(&mut tree).expect("chat list extracted");
        assert_eq!(data.metrics.max_width, 736);
        assert_eq!(data.metrics.pad_x, 24);
        assert_eq!(data.metrics.pad_y, 24);
        assert_eq!(data.rows.len(), 5);
        assert_eq!(data.rows[0].gap_above, 0);
        assert_eq!(data.rows[1].gap_above, 18);
        assert_eq!(data.rows[2].gap_above, 6);
        assert_eq!(data.rows[3].gap_above, 6);
        assert_eq!(data.rows[4].gap_above, 6);
        assert!(!data.rows[0].animate);
        assert!(!data.rows[1].animate);
        assert!(!data.rows[2].animate);
        assert!(data.rows[3].animate);
        assert!(data.rows[4].animate);
    }

    #[test]
    fn sync_splices_incremental_tail_and_resets_on_thread_switch() {
        let state = new_chat_list_state();
        let mut t1 = sample_chat(vec![markdown_box("t1-msg-1"), markdown_box("t1-msg-2")]);
        let initial = take_chat_list(&mut t1).expect("initial");
        assert_eq!(
            sync_chat_list_state(None, Some(&initial), &state),
            ChatSyncOutcome::Reset
        );
        assert_eq!(state.item_count(), 2);
        assert_eq!(
            sync_chat_list_state(Some(&initial), Some(&initial), &state),
            ChatSyncOutcome::Unchanged
        );

        let mut t1_app = sample_chat(vec![
            markdown_box("t1-msg-1"),
            markdown_box("t1-msg-2"),
            markdown_box("t1-msg-3"),
        ]);
        let appended = take_chat_list(&mut t1_app).expect("appended");
        assert_eq!(
            sync_chat_list_state(Some(&initial), Some(&appended), &state),
            ChatSyncOutcome::Updated
        );
        assert_eq!(state.item_count(), 3);

        let mut t2 = sample_chat(vec![markdown_box("t2-msg-1")]);
        let other_thread = take_chat_list(&mut t2).expect("other thread");
        assert_eq!(
            sync_chat_list_state(Some(&appended), Some(&other_thread), &state),
            ChatSyncOutcome::Reset
        );
        assert_eq!(state.item_count(), 1);
    }
}
