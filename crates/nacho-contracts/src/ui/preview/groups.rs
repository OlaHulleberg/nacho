use super::super::{ActionMatch, ActionPreview, ButtonVariant, UiActionReq, UiNode};
use super::{contains_surface, find_ui_node, visit_ui_mut};

#[derive(Debug)]
pub(super) enum Change {
    Replace,
    Segment,
    Disclosure(bool),
    Move(usize, usize, String, String),
}

fn matches(action: &ActionMatch, req: &UiActionReq) -> bool {
    action.service == req.service && action.action_id == req.action_id
}

pub(super) fn capture(
    spec: &ActionPreview,
    children: &[UiNode],
    req: &UiActionReq,
) -> Option<Change> {
    match spec {
        ActionPreview::Replace { on, .. } if on.iter().any(|action| matches(action, req)) => {
            Some(Change::Replace)
        }
        ActionPreview::Segments { .. } => children.iter().find_map(|child| {
            find_ui_node(child, &|node| {
                let UiNode::ActionButton {
                    id,
                    service,
                    plugin_id,
                    action_id,
                    payload,
                    disabled: false,
                    loading: false,
                    ..
                } = node
                else {
                    return None;
                };
                (id == &req.surface_id
                    && service == &req.service
                    && plugin_id == &req.plugin_id
                    && action_id == &req.action_id
                    && payload == &req.payload)
                    .then_some(Change::Segment)
            })
        }),
        ActionPreview::Disclosure { on, expanded }
            if matches(on, req) && contains_surface(children.first()?, &req.surface_id) =>
        {
            Some(Change::Disclosure(*expanded))
        }
        ActionPreview::Reorder { earlier, later } => {
            let (from, to) = if earlier.is_none() && later.is_none() {
                drag_indexes(children, req)?
            } else {
                let from = children
                    .iter()
                    .position(|child| contains_surface(child, &req.surface_id))?;
                let to = if earlier.as_ref().is_some_and(|a| matches(a, req)) {
                    from.checked_sub(1)?
                } else if later.as_ref().is_some_and(|a| matches(a, req)) {
                    from + 1
                } else {
                    return None;
                };
                (from, to)
            };
            Some(Change::Move(
                from,
                to,
                key(children, from)?.into(),
                key(children, to)?.into(),
            ))
        }
        _ => None,
    }
}

fn key(children: &[UiNode], index: usize) -> Option<&str> {
    match children.get(index)? {
        UiNode::Box { style, .. } | UiNode::Clickable { style, .. } => style.key.as_deref(),
        _ => None,
    }
}

fn drag_indexes(children: &[UiNode], req: &UiActionReq) -> Option<(usize, usize)> {
    let payload = req.payload.as_object()?;
    let source = payload.get("dragged")?;
    let target = payload.get("target")?;
    let (to, channel) = children.iter().enumerate().find_map(|(index, child)| {
        find_ui_node(child, &|node| {
            let UiNode::Clickable { id, style, .. } = node else {
                return None;
            };
            let drop = style.drop.as_ref()?;
            (id == &req.surface_id
                && drop.service == req.service
                && drop.plugin_id == req.plugin_id
                && drop.action_id == req.action_id
                && &drop.payload == target)
                .then(|| (index, drop.channel.clone()))
        })
    })?;
    let from = children.iter().position(|child| {
        find_ui_node(child, &|node| {
            let UiNode::Clickable { style, .. } = node else {
                return None;
            };
            let drag = style.drag.as_ref()?;
            (drag.channel == channel && &drag.payload == source).then_some(())
        })
        .is_some()
    })?;
    (from != to).then_some((from, to))
}

pub(super) fn project(node: &UiNode, change: &Change, surface: &str) -> Option<UiNode> {
    if let (Change::Replace, UiNode::Box { style, .. }) = (change, node)
        && let ActionPreview::Replace { replacement, .. } = style.action_preview.as_deref()?
    {
        return Some(replacement.clone());
    }
    let mut next = node.clone();
    let (style, children) = match &mut next {
        UiNode::Box { style, children }
        | UiNode::Scroll {
            style, children, ..
        } => (style, children),
        _ => return None,
    };
    match (change, style.action_preview.as_deref()?) {
        (
            Change::Segment,
            ActionPreview::Segments {
                selected,
                unselected,
            },
        ) => {
            if !children
                .iter()
                .any(|child| contains_surface(child, surface))
            {
                return None;
            }
            select_segment(children, surface, (*selected, *unselected));
        }
        (Change::Disclosure(was_open), ActionPreview::Disclosure { expanded, .. })
            if expanded == was_open =>
        {
            children.truncate(1);
            if !expanded {
                children.push(UiNode::Spinner {
                    label: None,
                    size: Some(16),
                });
            }
        }
        (Change::Move(from, to, source, target), ActionPreview::Reorder { .. })
            if key(children, *from)? == source && key(children, *to)? == target =>
        {
            let moved = children.remove(*from);
            children.insert(*to, moved);
        }
        _ => return None,
    }
    Some(next)
}

fn select_segment(
    children: &mut [UiNode],
    surface: &str,
    (selected, unselected): (ButtonVariant, ButtonVariant),
) {
    for child in children {
        visit_ui_mut(child, &mut |item| {
            if let UiNode::ActionButton { id, variant, .. } = item {
                *variant = if id == surface { selected } else { unselected };
            }
        });
    }
}
