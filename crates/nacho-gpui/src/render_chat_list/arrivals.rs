use std::cell::LazyCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nacho_contracts::ui::{AnimationSpec, UiNode};

use super::{VirtualListRow, align_front};

impl VirtualListRow {
    pub(super) fn key(&self) -> Option<&str> {
        match &self.node {
            UiNode::Box { style, .. } => style.key.as_deref(),
            UiNode::Clickable { id, .. } => Some(id),
            _ => None,
        }
    }

    pub(super) fn animation(&self) -> Option<&AnimationSpec> {
        match &self.node {
            UiNode::Box { style, .. } | UiNode::Clickable { style, .. } => style.animation.as_ref(),
            _ => None,
        }
    }

    pub(super) fn matches(&self, other: &Self) -> bool {
        self.key().is_some_and(|key| Some(key) == other.key()) || self.node == other.node
    }
}

pub(super) fn arrivals(
    old: &[Arc<VirtualListRow>],
    next: &[Arc<VirtualListRow>],
    active: &HashMap<usize, Instant>,
) -> HashMap<usize, Instant> {
    let (removed, added) = align_front(old, next);
    let previous = LazyCell::new(|| {
        old.iter()
            .enumerate()
            .filter_map(|(ix, row)| row.key().map(|key| (key, ix)))
            .collect::<HashMap<_, _>>()
    });
    let now = Instant::now();
    let mut starts = HashMap::new();
    for (ix, row) in next.iter().enumerate().skip(added) {
        let Some(spec) = row.animation().filter(|spec| !spec.repeat) else {
            continue;
        };
        let aligned = ix - added + removed;
        let old_ix = match row.key() {
            Some(key) if old.get(aligned).and_then(|r| r.key()) != Some(key) => {
                previous.get(key).copied()
            }
            _ => (aligned < old.len()).then_some(aligned),
        };
        let since = match old_ix {
            None => now,
            Some(i) => {
                let Some(start) = active.get(&i) else {
                    continue;
                };
                *start
            }
        };
        if now.duration_since(since) < Duration::from_millis(u64::from(spec.duration_ms.max(16))) {
            starts.insert(ix, since);
        }
    }
    starts
}
