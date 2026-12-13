use std::sync::Arc;

use nacho_contracts::ui::{SubmitPreview, UiActionReq, UiNode};

use super::NachoApp;
use crate::render_chat_list::{VirtualScrollEntry, take_virtual_scrolls};

pub(super) struct Preview {
    surface_id: String,
    original: Arc<UiNode>,
    lists: Vec<String>,
}

impl NachoApp {
    pub(super) fn begin_preview(&mut self, request: &UiActionReq) {
        self.frame_action = Some(request.action_id.clone());
        if self.preview.is_some()
            || request.payload.get("fields").is_none() && request.payload.get("text").is_none()
        {
            return;
        }
        let Some(root) = self.ui_root.as_mut() else {
            return;
        };
        let matches = |node: &UiNode| preview_spec(node, request).is_some();
        let Some(mut replacement) = find_mut(Arc::make_mut(root), &matches)
            .and_then(|node| preview_spec(node, request))
            .and_then(|(spec, text)| bind_text(spec, text))
        else {
            return;
        };
        let lists = take_virtual_scrolls(&mut replacement);
        if lists.keys().any(|id| self.virtual_scrolls.contains_key(id)) {
            return;
        }
        let original = Arc::clone(root);
        let Some(slot) = find_mut(Arc::make_mut(root), &matches) else {
            return;
        };
        *slot = replacement;
        self.preview = Some(Preview {
            surface_id: request.surface_id.clone(),
            original,
            lists: lists.keys().cloned().collect(),
        });
        for (id, data) in lists {
            self.virtual_scrolls
                .insert(id, VirtualScrollEntry::new(data, true));
        }
    }

    pub(super) fn finish_preview(&mut self, surface_id: &str) {
        if let Some(preview) = self.preview.take_if(|p| p.surface_id == surface_id) {
            self.ui_root = Some(preview.original);
            for id in preview.lists {
                self.virtual_scrolls.remove(&id);
            }
        }
    }

    pub(super) fn supersedes_preview(&mut self, next: &UiNode) -> bool {
        if self
            .preview
            .as_ref()
            .is_some_and(|p| p.original.as_ref() == next)
        {
            return false;
        }
        self.preview = None;
        true
    }
}

fn preview_spec<'a, 'b>(
    node: &'a UiNode,
    request: &'b UiActionReq,
) -> Option<(&'a SubmitPreview, &'b str)> {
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
    if text.is_empty()
        || spec
            .skip_prefix
            .as_ref()
            .is_some_and(|prefix| text.starts_with(prefix))
    {
        return None;
    }
    Some((spec, text))
}

fn bind_text(spec: &SubmitPreview, text: &str) -> Option<UiNode> {
    let mut replacement = spec.replacement.clone();
    let matches =
        |node: &UiNode| matches!(node, UiNode::SelectableText { id, .. } if id == &spec.text_id);
    if let UiNode::SelectableText { value, .. } = find_mut(&mut replacement, &matches)? {
        *value = text.to_owned();
    }
    Some(replacement)
}

fn find_mut<'a>(
    node: &'a mut UiNode,
    matches: &impl Fn(&UiNode) -> bool,
) -> Option<&'a mut UiNode> {
    if matches(node) {
        return Some(node);
    }
    match node {
        UiNode::Box { children, .. }
        | UiNode::Column { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Overlay { children, .. }
        | UiNode::Clickable { children, .. }
        | UiNode::Grid { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Card { children, .. }
        | UiNode::Collapsible { children, .. } => children
            .iter_mut()
            .find_map(|child| find_mut(child, matches)),
        UiNode::SplitPane { first, second, .. } => {
            find_mut(first, matches).or_else(|| find_mut(second, matches))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nacho_contracts::ui::{NodeStyle, TextSize, UiTone};
    use serde_json::json;

    fn example() -> UiNode {
        UiNode::Box {
            style: NodeStyle {
                submit_preview: Some(Box::new(SubmitPreview {
                    service: "svc".into(),
                    action_id: "create".into(),
                    field_id: "name".into(),
                    text_id: "preview".into(),
                    skip_prefix: Some("/".into()),
                    replacement: UiNode::SelectableText {
                        id: "preview".into(),
                        value: String::new(),
                        size: TextSize::Sm,
                        tone: UiTone::Default,
                    },
                })),
                ..Default::default()
            },
            children: vec![],
        }
    }

    #[test]
    fn enter_and_button_payloads_bind_only_matching_nonempty_submissions() {
        let node = example();
        let mut req = UiActionReq {
            surface_id: "name".into(),
            service: "svc".into(),
            plugin_id: String::new(),
            action_id: "create".into(),
            payload: json!({"text":"  Alpha "}),
        };
        let (spec, text) = preview_spec(&node, &req).unwrap();
        assert!(
            matches!(bind_text(spec, text), Some(UiNode::SelectableText {value,..}) if value == "Alpha")
        );
        req.surface_id = "button".into();
        assert!(preview_spec(&node, &req).is_none());
        req.payload = json!({"fields":{"name":"Beta"}});
        assert_eq!(preview_spec(&node, &req).unwrap().1, "Beta");
        for ignored in [" ", " /special"] {
            req.payload = json!({"fields":{"name":ignored}});
            assert!(preview_spec(&node, &req).is_none());
        }
    }
}
