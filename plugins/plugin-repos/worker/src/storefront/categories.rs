use std::collections::{BTreeMap, BTreeSet};

use super::icon;
use crate::{PluginEntryView, escape_html};

pub(super) struct Categories {
    promoted: Vec<String>,
    other: bool,
}

impl Categories {
    pub fn new(entries: &[&PluginEntryView]) -> Self {
        let mut members = BTreeMap::<String, BTreeSet<&str>>::new();
        for entry in entries {
            members.entry(key(entry)).or_default().insert(&entry.id);
        }
        let mut counts: Vec<_> = members.into_iter().collect();
        counts.sort_by_key(|(_, ids)| std::cmp::Reverse(ids.len()));
        let total = counts.len();
        let mut promoted: Vec<_> = counts
            .into_iter()
            .filter(|(cat, ids)| cat != "other" && ids.len() >= 2)
            .take(6)
            .map(|(cat, _)| cat)
            .collect();
        promoted.sort_by_key(|cat| presentation(cat).0);
        Self {
            other: total > promoted.len(),
            promoted,
        }
    }

    pub fn group(&self, entry: &PluginEntryView) -> String {
        let cat = key(entry);
        if self.promoted.contains(&cat) {
            cat
        } else {
            "other".to_owned()
        }
    }

    pub fn tabs(&self, total: usize) -> String {
        let mut tabs = format!(
            r#"<button data-act="category" data-v="" aria-pressed="true">{}All plugins<span class="number">{total}</span></button>"#,
            icon("layout-grid", 16)
        );
        for group in self
            .promoted
            .iter()
            .map(String::as_str)
            .chain(self.other.then_some("other"))
        {
            let (_, symbol, label, _) = presentation(group);
            tabs.push_str(&format!(
                r#"<button data-act="category" data-v="{}" aria-pressed="false">{}{}</button>"#,
                escape_html(group),
                icon(symbol, 16),
                escape_html(&label)
            ));
        }
        tabs
    }
}

fn key(entry: &PluginEntryView) -> String {
    let key = entry.category.trim().to_lowercase();
    if key.is_empty() {
        "other".to_owned()
    } else {
        key
    }
}

pub(super) fn presentation(category: &str) -> (u8, &'static str, String, String) {
    let (rank, icon, label, kind) = match category {
        "providers" => (0, "cpu", "Providers", "Provider"),
        "runtimes" => (1, "terminal", "Runtimes", "Runtime"),
        "tools" => (2, "wrench", "Tools", "Tool"),
        "ui" => (3, "panels-top-left", "Interface", "Interface"),
        "core" => (4, "box", "Core", "Core"),
        "agents" => (5, "users", "Agents", "Agent"),
        other => {
            let mut label = other.replace(['-', '_'], " ");
            if let Some(first) = label.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            return (6, "puzzle", label.clone(), label);
        }
    };
    (rank, icon, label.to_owned(), kind.to_owned())
}
