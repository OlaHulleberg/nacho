use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use super::categories::{Categories, presentation};
use super::editorial::{FEATURED, PICKS, artwork_id, copy};
use super::icon;
use crate::{PluginEntryView, RepoIndexView, escape_html};

pub(super) struct Catalog {
    categories: Categories,
    cards: Vec<Card>,
}

struct Card {
    html: String,
    pick: usize,
    featured: usize,
}

impl Catalog {
    pub fn new(index: &RepoIndexView, fingerprint: &str) -> Self {
        let mut ids = BTreeSet::new();
        let entries: Vec<_> = index
            .plugins
            .iter()
            .filter(|p| !p.id.is_empty() && ids.insert(&p.id))
            .collect();
        let categories = Categories::new(&entries);
        let mut titles = BTreeMap::new();
        for entry in &entries {
            *titles.entry(display_name(entry)).or_insert(0) += 1;
        }
        let repo = encode(&index.repo.url);
        let fp = encode(fingerprint);
        let mut cards = Vec::new();
        for (i, entry) in entries.iter().enumerate() {
            let id = encode(&entry.id);
            let link = format!("nacho://install?repo={repo}&amp;id={id}&amp;fp={fp}");
            let rank = |order: &[&str]| {
                order
                    .iter()
                    .position(|v| *v == entry.id)
                    .unwrap_or(order.len() + i)
            };
            let pick = rank(PICKS);
            let name = display_name(entry);
            let title = if titles[name] > 1 {
                format!("{name} · {}", entry.id)
            } else {
                name.to_owned()
            };
            let html = render_card(entry, &title, &categories.group(entry), &link, pick);
            cards.push(Card {
                html,
                pick,
                featured: rank(FEATURED),
            });
        }
        Self { categories, cards }
    }

    pub fn is_empty(&self) -> bool {
        self.cards.is_empty()
    }

    pub fn picks(&self) -> String {
        let mut cards: Vec<_> = self.cards.iter().collect();
        cards.sort_by_key(|card| card.pick);
        cards.iter().take(3).map(|c| c.html.as_str()).collect()
    }

    pub fn results(&self) -> String {
        let mut cards: Vec<_> = self.cards.iter().collect();
        cards.sort_by_key(|card| card.featured);
        cards.iter().map(|c| c.html.as_str()).collect()
    }

    pub fn tabs(&self) -> String {
        self.categories.tabs(self.cards.len())
    }
}

fn render_card(
    entry: &PluginEntryView,
    title: &str,
    group: &str,
    link: &str,
    pick: usize,
) -> String {
    let title = escape_html(title);
    let (summary, tile) = identity(entry, group);
    let (_, _, _, kind) = presentation(group);
    format!(
        r##"<article class="entry" role="listitem" data-id="{id}" data-cat="{cat}" data-pick="{pick}">
            <div class="identity row">{tile}
              <a class="name" href="#plugin/{route}"><span>{title}</span><span class="type">{kind}</span></a>
              <button class="square bookmark" data-act="save" data-v="{id}" aria-label="Save {title}" aria-pressed="false">{bookmark}</button>
            </div>
            <p class="desc">{summary}</p>
            <div class="cardFoot row between"><span class="mono">v{version} · {size} KiB</span>
              <a class="jump" aria-label="Open in Nacho · {title}" href="{link}">Open in Nacho {jump}</a>
            </div>
        </article>"##,
        id = escape_html(&entry.id),
        route = encode(&entry.id),
        cat = escape_html(group),
        kind = escape_html(&kind),
        version = escape_html(&entry.version),
        size = entry.size_bytes.div_ceil(1024),
        bookmark = icon("bookmark", 18),
        jump = icon("arrow-up-right", 14),
    )
}

fn display_name(entry: &PluginEntryView) -> &str {
    if let Some((title, _)) = copy(artwork_id(&entry.id)) {
        return title;
    }
    match entry.name.trim() {
        "" => &entry.id,
        title => title,
    }
}

fn identity(entry: &PluginEntryView, group: &str) -> (String, String) {
    let art = artwork_id(&entry.id);
    let summary = match copy(art) {
        Some((_, desc)) => escape_html(desc),
        None => escape_html(match entry.summary.trim() {
            "" => entry.id.as_str(),
            text => text,
        }),
    };
    if let Some(svg) = entry.icon.as_deref().and_then(safe_inline_svg) {
        let tile = format!(r#"<span class="tile brand" aria-hidden="true">{svg}</span>"#);
        return (summary, tile);
    }
    if copy(art).is_some() {
        let tile = format!(
            r##"<span class="tile" aria-hidden="true"><svg><use href="#tile-{art}"/></svg></span>"##
        );
        return (summary, tile);
    }
    let symbol = icon(presentation(group).1, 30);
    let tile = format!(r#"<span class="tile fallback" aria-hidden="true">{symbol}</span>"#);
    (summary, tile)
}

fn safe_inline_svg(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if !trimmed.starts_with("<svg") || !trimmed.ends_with("</svg>") {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("<script") || lower.contains("javascript:") || lower.contains(" on") {
        return None;
    }
    Some(trimmed)
}

fn encode(value: &str) -> String {
    let mut output = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            output.push(char::from(byte));
        } else {
            let _ = write!(output, "%{byte:02X}");
        }
    }
    output
}
