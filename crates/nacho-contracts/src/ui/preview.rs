use super::{
    ActionMatch, ActionPreview, DropdownItem, NodeStyle, UiActionReq, UiNode, patch::node_id,
};

pub fn find_ui_node<T>(node: &UiNode, visit: &impl Fn(&UiNode) -> Option<T>) -> Option<T> {
    if let Some(found) = visit(node) {
        return Some(found);
    }
    let next = |child| find_ui_node(child, visit);
    match node {
        UiNode::Box { children, .. }
        | UiNode::Column { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Overlay { children, .. }
        | UiNode::Clickable { children, .. }
        | UiNode::Grid { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Card { children, .. }
        | UiNode::Collapsible { children, .. } => children.iter().find_map(next),
        UiNode::SplitPane { first, second, .. } => next(first).or_else(|| next(second)),
        UiNode::Composer {
            bottom_left,
            bottom_right,
            ..
        } => bottom_left.iter().chain(bottom_right).find_map(next),
        _ => None,
    }
}

pub fn contains_surface(node: &UiNode, id: &str) -> bool {
    !id.is_empty()
        && find_ui_node(node, &|child| {
            let item =
                matches!(child, UiNode::Dropdown { items, .. } if items.iter().any(|i| i.id == id));
            (item || node_id(child) == Some(id)).then_some(())
        })
        .is_some()
}

#[derive(Debug)]
pub struct UiPreview {
    target: Target,
    surface: String,
}

#[derive(Debug)]
enum Target {
    Overlay(String),
    Exit(String),
    Submission(Option<String>, Box<UiNode>),
    Dropdown(String, Box<DropdownItem>),
    Navigation(String, Option<String>, Vec<ActionMatch>),
    Choice(Option<String>, bool),
}

fn selection(style: &NodeStyle) -> Option<&str> {
    style.compact_pane.as_ref()?.primary_selection.as_deref()
}

fn selected_item<'a>(items: &'a [DropdownItem], req: &UiActionReq) -> Option<&'a DropdownItem> {
    let matches = |item: &DropdownItem| {
        item.service == req.service
            && item.action_id == req.action_id
            && item.plugin_id == req.plugin_id
    };
    if !items.iter().any(|item| item.active && matches(item)) {
        return None;
    }
    items.iter().find(|item| {
        item.id == req.surface_id && !item.disabled && matches(item) && item.payload == req.payload
    })
}

impl UiPreview {
    pub fn exit(root: &UiNode, req: &UiActionReq) -> Option<Self> {
        find_ui_node(root, &|node| {
            let UiNode::Box { style, .. } = node else {
                return None;
            };
            let exit = style.exit.as_ref()?;
            let key = style.key.as_ref()?;
            let matches = exit
                .on
                .iter()
                .any(|m| m.service == req.service && m.action_id == req.action_id);
            (matches && contains_surface(node, &req.surface_id)).then(|| Self {
                target: Target::Exit(key.clone()),
                surface: req.surface_id.clone(),
            })
        })
    }

    pub fn is_submission(&self) -> bool {
        matches!(self.target, Target::Submission(..))
    }

    pub fn capture(root: &UiNode, req: &UiActionReq) -> Option<Self> {
        let target = find_ui_node(root, &|node| match node {
            UiNode::Overlay {
                id,
                dismiss: Some(dismiss),
                ..
            } if dismiss.service == req.service
                && dismiss.action_id == req.action_id
                && dismiss.plugin_id == req.plugin_id
                && contains_surface(node, &req.surface_id) =>
            {
                Some(Target::Overlay(id.clone()))
            }
            UiNode::Dropdown { id, items, .. } => selected_item(items, req)
                .map(|item| Target::Dropdown(id.clone(), Box::new(item.clone()))),
            UiNode::Box { style, .. } => {
                if let Some(replacement) = submission_preview(node, req) {
                    return Some(Target::Submission(style.key.clone(), Box::new(replacement)));
                }
                let ActionPreview::Navigate { on, .. } = style.action_preview.as_deref()? else {
                    return None;
                };
                let key = style.key.as_ref()?;
                on.iter()
                    .any(|m| m.service == req.service && m.action_id == req.action_id)
                    .then(|| {
                        Target::Navigation(
                            key.clone(),
                            selection(style).map(str::to_owned),
                            on.clone(),
                        )
                    })
            }
            UiNode::Clickable {
                id,
                service,
                action_id,
                style,
                active,
                ..
            } if id == &req.surface_id
                && service == &req.service
                && action_id == &req.action_id =>
            {
                let ActionPreview::Choice { group, .. } = style.action_preview.as_deref()? else {
                    return None;
                };
                Some(Target::Choice(group.clone(), group.is_some() || !active))
            }
            _ => None,
        })?;
        Some(Self {
            target,
            surface: req.surface_id.clone(),
        })
    }

    pub fn same_target(&self, other: &Self) -> bool {
        match (&self.target, &other.target) {
            (Target::Submission(a, _), Target::Submission(b, _)) => a == b,
            (Target::Exit(a), Target::Exit(b))
            | (Target::Dropdown(a, _), Target::Dropdown(b, _))
            | (Target::Overlay(a), Target::Overlay(b))
            | (Target::Navigation(a, ..), Target::Navigation(b, ..)) => a == b,
            (Target::Choice(a, _), Target::Choice(b, _)) => {
                a == b && (a.is_some() || self.surface == other.surface)
            }
            _ => false,
        }
    }

    pub fn project(&self, node: &UiNode) -> Option<UiNode> {
        match (&self.target, node) {
            (Target::Submission(key, replacement), UiNode::Box { style, .. })
                if &style.key == key && style.submit_preview.is_some() =>
            {
                Some((**replacement).clone())
            }
            (Target::Exit(key), UiNode::Box { style, .. }) if style.key.as_ref() == Some(key) => {
                Some(UiNode::Column {
                    gap: 0,
                    children: Vec::new(),
                })
            }
            (Target::Overlay(key), UiNode::Overlay { id, .. }) if key == id => {
                Some(UiNode::Column {
                    gap: 0,
                    children: Vec::new(),
                })
            }
            (Target::Dropdown(key, item), UiNode::Dropdown { id, items, .. }) if key == id => {
                project_dropdown(node, items, item)
            }
            (Target::Navigation(key, original, _), UiNode::Box { style, .. })
                if style.key.as_ref() == Some(key) && selection(style) == original.as_deref() =>
            {
                let ActionPreview::Navigate { placeholder, .. } =
                    style.action_preview.as_deref()?
                else {
                    return None;
                };
                Some(UiNode::Box {
                    style: style.clone(),
                    children: vec![placeholder.clone()],
                })
            }
            (Target::Navigation(_, _, on), _) => project_selection(node, &self.surface, on),
            (
                Target::Choice(group, selected),
                UiNode::Clickable {
                    id, style, active, ..
                },
            ) => {
                let ActionPreview::Choice {
                    group: other,
                    alternate,
                } = style.action_preview.as_deref()?
                else {
                    return None;
                };
                let own = id == &self.surface;
                (group == other && (own || group.is_some()) && *active != (own && *selected))
                    .then(|| alternate.clone())
            }
            _ => None,
        }
    }
}

fn project_selection(node: &UiNode, surface: &str, on: &[ActionMatch]) -> Option<UiNode> {
    let (id, service, action, active) = match node {
        UiNode::ListItem {
            id,
            service,
            action_id,
            active,
            ..
        }
        | UiNode::Clickable {
            id,
            service,
            action_id,
            active,
            ..
        } => (id, service, action_id, *active),
        _ => return None,
    };
    let selected = id == surface;
    if active == selected
        || !on
            .iter()
            .any(|m| &m.service == service && &m.action_id == action)
    {
        return None;
    }
    let mut next = node.clone();
    match &mut next {
        UiNode::ListItem { active, .. } => *active = selected,
        UiNode::Clickable { active, style, .. } => {
            *active = selected;
            style.bg = selected.then_some(super::SurfaceBg::Card);
        }
        _ => return None,
    }
    Some(next)
}

fn project_dropdown(
    node: &UiNode,
    items: &[DropdownItem],
    selected: &DropdownItem,
) -> Option<UiNode> {
    if !items.iter().any(|i| {
        i.id == selected.id
            && i.payload == selected.payload
            && !i.disabled
            && i.service == selected.service
            && i.plugin_id == selected.plugin_id
            && i.action_id == selected.action_id
    }) {
        return None;
    }
    let mut next = node.clone();
    if let UiNode::Dropdown {
        label,
        icon,
        subtitle,
        items,
        ..
    } = &mut next
    {
        label.clone_from(&selected.label);
        if selected.icon.is_some() {
            icon.clone_from(&selected.icon);
        }
        *subtitle = None;
        for item in items {
            item.active = item.id == selected.id;
        }
    }
    Some(next)
}

fn submission_preview(node: &UiNode, request: &UiActionReq) -> Option<UiNode> {
    let UiNode::Box { style, .. } = node else {
        return None;
    };
    let spec = style.submit_preview.as_deref()?;
    if spec.service != request.service || spec.action_id != request.action_id {
        return None;
    }
    let text = request.payload["fields"]
        .get(&spec.field_id)
        .or_else(|| (request.surface_id == spec.field_id).then(|| &request.payload["text"]))?
        .as_str()?
        .trim();
    let has_media = ["images", "attachments", "audio"].iter().any(|key| {
        request.payload[key]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    });
    let text = if text.is_empty() && has_media {
        "Attachment"
    } else {
        text
    };
    if text.is_empty()
        || spec
            .skip_prefix
            .as_ref()
            .is_some_and(|prefix| text.starts_with(prefix))
    {
        return None;
    }

    let mut replacement = spec.replacement.clone();
    let mut bound = false;
    visit_ui_mut(&mut replacement, &mut |node| {
        if let UiNode::SelectableText { id, value, .. } = node
            && id == &spec.text_id
        {
            *value = text.to_owned();
            bound = true;
        }
    });
    bound.then_some(replacement)
}

pub fn visit_ui_mut(node: &mut UiNode, visit: &mut impl FnMut(&mut UiNode)) {
    visit(node);
    match node {
        UiNode::Box { children, .. }
        | UiNode::Column { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Overlay { children, .. }
        | UiNode::Clickable { children, .. }
        | UiNode::Grid { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Card { children, .. }
        | UiNode::Collapsible { children, .. } => {
            for child in children {
                visit_ui_mut(child, visit);
            }
        }
        UiNode::Composer {
            bottom_left,
            bottom_right,
            ..
        } => {
            for child in bottom_left.iter_mut().chain(bottom_right) {
                visit_ui_mut(child, visit);
            }
        }
        UiNode::SplitPane { first, second, .. } => {
            visit_ui_mut(first, visit);
            visit_ui_mut(second, visit);
        }
        _ => {}
    }
}
