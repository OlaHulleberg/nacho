use super::super::{DropdownItem, UiActionReq, UiNode};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Section {
    Main,
    Side,
    Footer,
}

fn selectable(items: &[DropdownItem], req: &UiActionReq) -> bool {
    let matches = |item: &DropdownItem| {
        item.service == req.service
            && item.action_id == req.action_id
            && item.plugin_id == req.plugin_id
    };
    items.iter().any(|item| item.active && matches(item))
        && items.iter().any(|item| {
            item.id == req.surface_id
                && !item.disabled
                && matches(item)
                && item.payload == req.payload
        })
}

pub(super) fn section(node: &UiNode, req: &UiActionReq) -> Option<Section> {
    let UiNode::Dropdown {
        items, side_panel, ..
    } = node
    else {
        return None;
    };
    if selectable(items, req) {
        return Some(Section::Main);
    }
    let side = side_panel.as_ref()?;
    if selectable(&side.items, req) {
        return Some(Section::Side);
    }
    side.footer_picker
        .as_ref()?
        .options
        .iter()
        .any(|item| {
            item.id == req.surface_id
                && !item.disabled
                && item.service == req.service
                && item.action_id == req.action_id
                && item.plugin_id == req.plugin_id
                && item.payload == req.payload
        })
        .then_some(Section::Footer)
}

pub(super) fn project(node: &UiNode, part: Section, req: &UiActionReq) -> Option<UiNode> {
    if section(node, req)? != part {
        return None;
    }
    let mut next = node.clone();
    let UiNode::Dropdown {
        label,
        icon,
        subtitle,
        items,
        side_panel,
        ..
    } = &mut next
    else {
        return None;
    };
    match part {
        Section::Main => {
            let selected = items.iter().find(|item| item.id == req.surface_id)?;
            label.clone_from(&selected.label);
            if selected.icon.is_some() {
                icon.clone_from(&selected.icon);
            }
            *subtitle = None;
            select(items, req);
        }
        Section::Side => select(&mut side_panel.as_mut()?.items, req),
        Section::Footer => {
            for item in &mut side_panel.as_mut()?.footer_picker.as_mut()?.options {
                item.active = item.id == req.surface_id;
            }
        }
    }
    Some(next)
}

fn select(items: &mut [DropdownItem], req: &UiActionReq) {
    for item in items {
        if item.service == req.service
            && item.action_id == req.action_id
            && item.plugin_id == req.plugin_id
        {
            item.active = item.id == req.surface_id;
        }
    }
}
