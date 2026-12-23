use std::cell::LazyCell;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use nacho_contracts::ui::{ExitKind, ExitMotion, UiActionReq, UiNode};

const REVERSE_MS: u64 = 160;
const TRAVEL_PX: f32 = 8.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitPhase {
    Animating,
    Hidden,
    Settled,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExitFrame {
    pub opacity: f32,
    pub dx: f32,
    pub dy: f32,
    pub reveal: f32,
    pub collapse: bool,
    pub phase: ExitPhase,
}

#[derive(Debug, Clone)]
pub struct ExitEntry {
    pub spec: ExitMotion,
    pub started: Instant,
    pub reversing: Option<(Instant, f32)>,
    pub action_surface: String,
    pub settled: bool,
    pub parent_path: String,
    pub child_index: usize,
    pub retained: UiNode,
}

#[derive(Debug, Default)]
pub struct Exits {
    entries: HashMap<String, ExitEntry>,
}

impl Exits {
    pub fn begin_for_action(
        &mut self,
        root: Option<&UiNode>,
        req: &UiActionReq,
        now: Instant,
    ) -> bool {
        let Some(root) = root else {
            return false;
        };
        let Some(found) = find_exit_target(root, "root", req) else {
            return false;
        };
        self.entries.insert(
            found.key,
            ExitEntry {
                spec: found.spec,
                started: now,
                reversing: None,
                action_surface: req.surface_id.clone(),
                settled: false,
                parent_path: found.parent_path,
                child_index: found.child_index,
                retained: found.node,
            },
        );
        true
    }

    pub fn finish_action(
        &mut self,
        action_surface: &str,
        accepted: bool,
        root: Option<&UiNode>,
        now: Instant,
    ) {
        let present = root.map(collect_keys).unwrap_or_default();
        let keys: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.action_surface == action_surface)
            .map(|(k, _)| k.clone())
            .collect();
        for key in keys {
            let Some(entry) = self.entries.get_mut(&key) else {
                continue;
            };
            entry.settled = true;
            if !accepted || present.contains(&key) {
                let painted = exit_progress(entry, now, false);
                entry.reversing = Some((now, painted));
            }
        }
        self.prune(root, now, false);
    }

    pub fn prune(&mut self, root: Option<&UiNode>, now: Instant, reduced: bool) {
        let present = LazyCell::new(|| root.map(collect_keys).unwrap_or_default());
        self.entries.retain(|key, entry| {
            if let Some((rev_start, _)) = entry.reversing {
                if reduced {
                    return false;
                }
                return now.duration_since(rev_start) < Duration::from_millis(REVERSE_MS);
            }
            if !entry.settled {
                return true;
            }
            if present.contains(key) {
                return false;
            }
            if reduced {
                return false;
            }
            let dur = Duration::from_millis(u64::from(entry.spec.duration_ms.max(16)));
            now.duration_since(entry.started) < dur
        });
    }

    pub fn frame(&self, key: &str, now: Instant, reduced: bool) -> Option<ExitFrame> {
        let entry = self.entries.get(key)?;
        let progress = exit_progress(entry, now, reduced);
        let reversing = entry.reversing.is_some();
        let phase = if !reversing && progress >= 1.0 {
            ExitPhase::Hidden
        } else if !reduced && (if reversing { progress > 0.0 } else { progress < 1.0 }) {
            ExitPhase::Animating
        } else {
            ExitPhase::Settled
        };
        let reveal = (1.0 - progress).clamp(0.0, 1.0);
        let (dx, dy) = exit_offset(entry.spec.kind, progress);
        Some(ExitFrame {
            opacity: reveal,
            dx,
            dy,
            reveal,
            collapse: entry.spec.collapse,
            phase,
        })
    }

    pub fn retained_for_parent(
        &self,
        parent_path: &str,
        children: &[UiNode],
        now: Instant,
        reduced: bool,
    ) -> Vec<(usize, String, UiNode)> {
        let live_keys =
            LazyCell::new(|| children.iter().filter_map(node_key).collect::<HashSet<_>>());
        let mut out = Vec::new();
        for (key, entry) in &self.entries {
            if entry.parent_path != parent_path || live_keys.contains(key.as_str()) {
                continue;
            }
            if entry.reversing.is_some() || reduced {
                continue;
            }
            let dur = Duration::from_millis(u64::from(entry.spec.duration_ms.max(16)));
            if now.duration_since(entry.started) < dur {
                out.push((entry.child_index, key.clone(), entry.retained.clone()));
            }
        }
        out.sort_by_key(|(idx, _, _)| *idx);
        out
    }
}

fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

fn exit_progress(entry: &ExitEntry, now: Instant, reduced: bool) -> f32 {
    if let Some((rev_start, from)) = entry.reversing {
        if reduced {
            return 0.0;
        }
        let t = now.duration_since(rev_start).as_secs_f32() * 1000.0 / REVERSE_MS as f32;
        return from * (1.0 - ease_out(t));
    }
    if reduced {
        return 1.0;
    }
    let dur = entry.spec.duration_ms.max(16) as f32;
    let t = now.duration_since(entry.started).as_secs_f32() * 1000.0 / dur;
    ease_out(t)
}

fn exit_offset(kind: ExitKind, progress: f32) -> (f32, f32) {
    match kind {
        ExitKind::Fade => (0.0, 0.0),
        ExitKind::SlideUp => (0.0, -TRAVEL_PX * progress),
        ExitKind::SlideDown => (0.0, TRAVEL_PX * progress),
        ExitKind::SlideLeft => (-TRAVEL_PX * progress, 0.0),
        ExitKind::SlideRight => (TRAVEL_PX * progress, 0.0),
    }
}

struct FoundExit {
    key: String,
    spec: ExitMotion,
    parent_path: String,
    child_index: usize,
    node: UiNode,
}

fn find_exit_target(node: &UiNode, path: &str, req: &UiActionReq) -> Option<FoundExit> {
    find_in_children(node, path, req)
}

fn find_in_children(node: &UiNode, path: &str, req: &UiActionReq) -> Option<FoundExit> {
    let (tag, children): (&str, &[UiNode]) = match node {
        UiNode::Box { children, .. } => ("b", children),
        UiNode::Clickable { children, .. } => ("k", children),
        UiNode::Scroll { children, .. } => ("s", children),
        UiNode::Overlay { children, .. } => ("ov", children),
        UiNode::Column { children, .. } => ("c", children),
        UiNode::Row { children, .. } => ("r", children),
        UiNode::Grid { children, .. } => ("g", children),
        UiNode::Card { children, .. } => ("k", children),
        UiNode::Collapsible { children, .. } => ("d", children),
        UiNode::SplitPane { first, second, .. } => {
            return find_in_children(first, &format!("{path}-sp0"), req)
                .or_else(|| find_in_children(second, &format!("{path}-sp1"), req));
        }
        UiNode::Composer {
            bottom_left,
            bottom_right,
            ..
        } => {
            for (idx, child) in bottom_left.iter().enumerate() {
                if let Some(found) = check_child(child, path, "cl", idx, req) {
                    return Some(found);
                }
            }
            for (idx, child) in bottom_right.iter().enumerate() {
                if let Some(found) = check_child(child, path, "cr", idx, req) {
                    return Some(found);
                }
            }
            return None;
        }
        _ => return None,
    };
    for (idx, child) in children.iter().enumerate() {
        if let Some(found) = check_child(child, path, tag, idx, req) {
            return Some(found);
        }
    }
    None
}

fn check_child(
    child: &UiNode,
    parent_path: &str,
    tag: &str,
    idx: usize,
    req: &UiActionReq,
) -> Option<FoundExit> {
    let child_path = child_segment(child, parent_path, tag, idx);
    if let Some(deeper) = find_in_children(child, &child_path, req) {
        return Some(deeper);
    }
    if let UiNode::Box { style, .. } = child
        && let (Some(key), Some(spec)) = (style.key.as_ref(), style.exit.as_ref())
        && matches_action(spec, req)
        && subtree_contains_surface(child, &req.surface_id)
    {
        return Some(FoundExit {
            key: key.clone(),
            spec: (**spec).clone(),
            parent_path: parent_path.to_owned(),
            child_index: idx,
            node: child.clone(),
        });
    }
    None
}

pub fn child_segment(node: &UiNode, parent_path: &str, tag: &str, idx: usize) -> String {
    if let Some(key) = node_key(node) {
        return format!("{parent_path}-{tag}k:{key}");
    }
    format!("{parent_path}-{tag}{idx}")
}

pub fn node_key(node: &UiNode) -> Option<&str> {
    match node {
        UiNode::Box { style, .. }
        | UiNode::Clickable { style, .. }
        | UiNode::Scroll { style, .. } => style.key.as_deref(),
        _ => None,
    }
}

fn matches_action(spec: &ExitMotion, req: &UiActionReq) -> bool {
    spec.on
        .iter()
        .any(|item| item.service == req.service && item.action_id == req.action_id)
}

fn subtree_contains_surface(node: &UiNode, surface_id: &str) -> bool {
    if surface_id.is_empty() {
        return false;
    }
    match node {
        UiNode::ActionButton { id, .. }
        | UiNode::ListItem { id, .. }
        | UiNode::ToggleSwitch { id, .. }
        | UiNode::Dropdown { id, .. }
        | UiNode::Overlay { id, .. } => id == surface_id,
        UiNode::Clickable { id, children, .. } => {
            id == surface_id
                || children
                    .iter()
                    .any(|c| subtree_contains_surface(c, surface_id))
        }
        UiNode::Box { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Column { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Grid { children, .. }
        | UiNode::Card { children, .. }
        | UiNode::Collapsible { children, .. } => children
            .iter()
            .any(|c| subtree_contains_surface(c, surface_id)),
        UiNode::SplitPane { first, second, .. } => {
            subtree_contains_surface(first, surface_id)
                || subtree_contains_surface(second, surface_id)
        }
        UiNode::Composer {
            field_id,
            bottom_left,
            bottom_right,
            ..
        } => {
            field_id == surface_id
                || bottom_left
                    .iter()
                    .any(|c| subtree_contains_surface(c, surface_id))
                || bottom_right
                    .iter()
                    .any(|c| subtree_contains_surface(c, surface_id))
        }
        _ => false,
    }
}

fn collect_keys(root: &UiNode) -> HashSet<String> {
    let mut keys = HashSet::new();
    visit_keys(root, &mut keys);
    keys
}

fn visit_keys(node: &UiNode, out: &mut HashSet<String>) {
    if let Some(key) = node_key(node) {
        out.insert(key.to_owned());
    }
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
            for child in children {
                visit_keys(child, out);
            }
        }
        UiNode::SplitPane { first, second, .. } => {
            visit_keys(first, out);
            visit_keys(second, out);
        }
        UiNode::Composer {
            bottom_left,
            bottom_right,
            ..
        } => {
            for child in bottom_left.iter().chain(bottom_right.iter()) {
                visit_keys(child, out);
            }
        }
        _ => {}
    }
}
