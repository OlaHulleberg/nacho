use serde::{Deserialize, Serialize};

use super::{UiNode, UiSnapshot};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UiSlotUpdatedEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum UiPatchOp {
    SetMarkdownContent {
        id: String,
        content: String,
        #[serde(default)]
        append: bool,
    },
    SetCollapsibleCode {
        id: String,
        value: String,
        #[serde(default)]
        append: bool,
    },
    ReplaceNodeById {
        id: String,
        node: Box<UiNode>,
    },
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct UiPatchEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_id: Option<String>,
    #[serde(default)]
    pub ops: Vec<UiPatchOp>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct UiPatch {
    pub base_version: u64,
    pub version: u64,
    #[serde(default)]
    pub ops: Vec<UiPatchOp>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UiUpdateReq {
    #[serde(default)]
    pub since_version: Option<u64>,
    #[serde(default)]
    pub include_surfaces: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UiUpdateRes {
    Unchanged { version: u64 },
    Patch { patch: UiPatch },
    Snapshot { snapshot: Box<UiSnapshot> },
}

pub fn apply_patch_ops(root: &mut UiNode, ops: &[UiPatchOp]) -> bool {
    ops.iter().all(|op| apply_patch_op(root, op))
}

pub fn apply_patch_op(node: &mut UiNode, op: &UiPatchOp) -> bool {
    if try_apply_here(node, op) {
        return true;
    }
    apply_in_children(node, op)
}

pub fn coalesce_patch_ops(target: &mut Vec<UiPatchOp>, incoming: &[UiPatchOp]) {
    for op in incoming {
        if !try_merge_last(target.last_mut(), op) {
            target.push(op.clone());
        }
    }
}

fn merge_text(prev: &mut String, prev_append: &mut bool, next: &str, next_append: bool) {
    if next_append {
        prev.push_str(next);
    } else {
        prev.clear();
        prev.push_str(next);
        *prev_append = false;
    }
}

fn try_merge_last(last: Option<&mut UiPatchOp>, next: &UiPatchOp) -> bool {
    let Some(prev) = last else {
        return false;
    };
    match (prev, next) {
        (
            UiPatchOp::SetMarkdownContent {
                id: prev_id,
                content: prev_text,
                append: prev_append,
            },
            UiPatchOp::SetMarkdownContent {
                id: next_id,
                content: next_text,
                append: next_append,
            },
        ) if prev_id == next_id => {
            merge_text(prev_text, prev_append, next_text, *next_append);
            true
        }
        (
            UiPatchOp::SetCollapsibleCode {
                id: prev_id,
                value: prev_text,
                append: prev_append,
            },
            UiPatchOp::SetCollapsibleCode {
                id: next_id,
                value: next_text,
                append: next_append,
            },
        ) if prev_id == next_id => {
            merge_text(prev_text, prev_append, next_text, *next_append);
            true
        }
        (
            UiPatchOp::ReplaceNodeById {
                id: prev_id,
                node: prev_node,
            },
            UiPatchOp::ReplaceNodeById {
                id: next_id,
                node: next_node,
            },
        ) if prev_id == next_id => {
            prev_node.clone_from(next_node);
            true
        }
        _ => false,
    }
}

fn try_apply_here(node: &mut UiNode, op: &UiPatchOp) -> bool {
    match op {
        UiPatchOp::SetMarkdownContent {
            id,
            content,
            append,
        } => {
            if let UiNode::Markdown {
                id: node_id,
                content: node_content,
                ..
            } = node
                && node_id == id
            {
                if *append {
                    node_content.push_str(content);
                } else {
                    node_content.clone_from(content);
                }
                return true;
            }
            false
        }
        UiPatchOp::SetCollapsibleCode { id, value, append } => {
            if let UiNode::Collapsible {
                id: node_id,
                children,
                ..
            } = node
                && node_id == id
            {
                return apply_collapsible_code(children, value, *append);
            }
            false
        }
        UiPatchOp::ReplaceNodeById { id, node: next } => {
            if node_id(node) == Some(id.as_str()) {
                node.clone_from(next);
                return true;
            }
            false
        }
    }
}

fn apply_collapsible_code(children: &mut Vec<UiNode>, value: &str, append: bool) -> bool {
    for child in children.iter_mut().rev() {
        if let UiNode::Code { value: existing, .. } = child {
            if append {
                existing.push_str(value);
            } else {
                existing.clear();
                existing.push_str(value);
            }
            return true;
        }
    }
    children.push(UiNode::Code {
        value: value.to_owned(),
        language: None,
    });
    true
}

fn apply_in_children(node: &mut UiNode, op: &UiPatchOp) -> bool {
    match node {
        UiNode::Box { children, .. }
        | UiNode::Clickable { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Overlay { children, .. }
        | UiNode::Column { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Grid { children, .. }
        | UiNode::Card { children, .. }
        | UiNode::Collapsible { children, .. } => {
            children.iter_mut().rev().any(|child| apply_patch_op(child, op))
        }
        UiNode::SplitPane { first, second, .. } => {
            apply_patch_op(second, op) || apply_patch_op(first, op)
        }
        UiNode::Composer {
            bottom_left,
            bottom_right,
            ..
        } => {
            bottom_right
                .iter_mut()
                .rev()
                .any(|child| apply_patch_op(child, op))
                || bottom_left
                    .iter_mut()
                    .rev()
                    .any(|child| apply_patch_op(child, op))
        }
        _ => false,
    }
}

fn node_id(node: &UiNode) -> Option<&str> {
    match node {
        UiNode::Clickable { id, .. }
        | UiNode::Scroll { id, .. }
        | UiNode::Overlay { id, .. }
        | UiNode::SplitPane { id, .. }
        | UiNode::Dropdown { id, .. }
        | UiNode::SelectableText { id, .. }
        | UiNode::Markdown { id, .. }
        | UiNode::Image { id, .. }
        | UiNode::ActionButton { id, .. }
        | UiNode::ListItem { id, .. }
        | UiNode::ToggleSwitch { id, .. }
        | UiNode::Collapsible { id, .. }
        | UiNode::ImageGallery { id, .. }
        | UiNode::Canvas { id, .. } => Some(id.as_str()),
        UiNode::TextInput { field_id, .. } | UiNode::Composer { field_id, .. } => {
            Some(field_id.as_str())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{NodeStyle, UiTone};

    fn markdown(id: &str, content: &str) -> UiNode {
        UiNode::Markdown {
            id: id.to_owned(),
            content: content.to_owned(),
            stream_smooth: true,
        }
    }

    #[test]
    fn applies_markdown_append_and_replace_in_tail() {
        let mut root = UiNode::Box {
            style: NodeStyle::default(),
            children: vec![markdown("m1", "old"), markdown("m-live", "Hello")],
        };
        assert!(apply_patch_ops(
            &mut root,
            &[UiPatchOp::SetMarkdownContent {
                id: "m-live".to_owned(),
                content: " world".to_owned(),
                append: true,
            }]
        ));
        let UiNode::Box { children, .. } = &root else {
            panic!("expected box");
        };
        assert_eq!(children[0], markdown("m1", "old"));
        assert_eq!(children[1], markdown("m-live", "Hello world"));

        assert!(apply_patch_ops(
            &mut root,
            &[UiPatchOp::SetMarkdownContent {
                id: "m-live".to_owned(),
                content: "Replaced".to_owned(),
                append: false,
            }]
        ));
        let UiNode::Box { children, .. } = &root else {
            panic!("expected box");
        };
        assert_eq!(children[1], markdown("m-live", "Replaced"));
    }

    #[test]
    fn applies_collapsible_code_and_returns_false_on_missing_id() {
        let mut root = UiNode::Collapsible {
            id: "exec-1".to_owned(),
            title: "Live".to_owned(),
            subtitle: None,
            trailing: None,
            icon: None,
            tone: UiTone::Default,
            default_open: true,
            live: true,
            children: vec![UiNode::Code {
                value: "line1\n".to_owned(),
                language: None,
            }],
        };
        assert!(apply_patch_ops(
            &mut root,
            &[UiPatchOp::SetCollapsibleCode {
                id: "exec-1".to_owned(),
                value: "line2\n".to_owned(),
                append: true,
            }]
        ));
        let UiNode::Collapsible { children, .. } = &root else {
            panic!("expected collapsible");
        };
        assert_eq!(
            children[0],
            UiNode::Code {
                value: "line1\nline2\n".to_owned(),
                language: None,
            }
        );
        assert!(!apply_patch_ops(
            &mut root,
            &[UiPatchOp::SetMarkdownContent {
                id: "does-not-exist".to_owned(),
                content: "x".to_owned(),
                append: true,
            }]
        ));
    }

    #[test]
    fn coalesces_consecutive_stream_appends() {
        let mut ops = Vec::new();
        coalesce_patch_ops(
            &mut ops,
            &[UiPatchOp::SetMarkdownContent {
                id: "live".to_owned(),
                content: "Hel".to_owned(),
                append: true,
            }],
        );
        coalesce_patch_ops(
            &mut ops,
            &[UiPatchOp::SetMarkdownContent {
                id: "live".to_owned(),
                content: "lo".to_owned(),
                append: true,
            }],
        );
        assert_eq!(
            ops,
            vec![UiPatchOp::SetMarkdownContent {
                id: "live".to_owned(),
                content: "Hello".to_owned(),
                append: true,
            }]
        );
    }
}
