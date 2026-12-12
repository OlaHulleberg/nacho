mod cards;
mod categories;
mod editorial;

use crate::{INDEX_JSON, RepoIndexView, escape_html, fingerprint_from_hex};
use cards::Catalog;

const STYLE: &str = include_str!("storefront.css");
const ART: &str = include_str!("storefront/art.css");
const ICONS: &str = include_str!("storefront/icons.svg");
const LOGO: &str = include_str!("storefront/logo.url");
const NOTICES: &str = include_str!("storefront/notices.html");
const SCRIPT: &str = include_str!("storefront.js");
const DETAILS: &str = include_str!("storefront/details.js");
const COMMANDS: &str = include_str!("storefront/commands.js");
const COLLECTIONS: &str = include_str!("storefront/collections.js");

pub(crate) fn render(index: &RepoIndexView) -> String {
    let fp = fingerprint_from_hex(&index.repo.public_key);
    let catalog = Catalog::new(index, &fp);
    let repo = &index.repo;
    format!(
        include_str!("storefront/layout.html"),
        title = escape_html(&repo.name),
        url = escape_html(&repo.url),
        owner = escape_html(&repo.owner),
        description = escape_html(&repo.description),
        fingerprint = fp,
        logo = LOGO,
        style = STYLE,
        art = ART,
        icons = ICONS,
        notices = NOTICES,
        picks = catalog.picks(),
        shelf = if catalog.is_empty() { "hidden" } else { "" },
        categories = catalog.tabs(),
        results = catalog.results(),
        document = client_document(index),
        script = SCRIPT,
        details = DETAILS,
        commands = COMMANDS,
        collections = COLLECTIONS,
    )
}

fn client_document(index: &RepoIndexView) -> String {
    if serde_json::from_str::<RepoIndexView>(INDEX_JSON)
        .is_ok_and(|embedded| same_index(index, &embedded))
    {
        return INDEX_JSON.replace('<', r"\u003c");
    }
    let plugins: Vec<_> = index.plugins.iter().map(client_entry).collect();
    serde_json::json!({ "plugins": plugins })
        .to_string()
        .replace('<', r"\u003c")
}

fn client_entry(entry: &crate::PluginEntryView) -> serde_json::Value {
    serde_json::json!({
        "id": entry.id, "name": entry.name, "version": entry.version,
        "category": entry.category, "summary": entry.summary,
        "provides": entry.provides, "requires": entry.requires,
        "size_bytes": entry.size_bytes, "sha256": entry.sha256,
        "wasm_url": entry.wasm_url, "source_url": entry.source_url,
        "icon": entry.icon,
    })
}

fn same_index(index: &RepoIndexView, embedded: &RepoIndexView) -> bool {
    index.repo.public_key == embedded.repo.public_key
        && index.repo.url == embedded.repo.url
        && index.repo.name == embedded.repo.name
        && index.repo.owner == embedded.repo.owner
        && index.repo.description == embedded.repo.description
        && index.generated_at == embedded.generated_at
        && index.plugins.len() == embedded.plugins.len()
        && index.plugins.iter().zip(&embedded.plugins).all(same_entry)
}

fn same_entry((a, b): (&crate::PluginEntryView, &crate::PluginEntryView)) -> bool {
    a.id == b.id
        && a.version == b.version
        && a.name == b.name
        && a.summary == b.summary
        && a.category == b.category
        && a.provides == b.provides
        && a.requires == b.requires
        && a.wasm_url == b.wasm_url
        && a.source_url == b.source_url
        && a.sha256 == b.sha256
        && a.size_bytes == b.size_bytes
        && a.icon == b.icon
}

fn icon(name: &str, size: u8) -> String {
    format!(
        r##"<svg aria-hidden="true" width="{size}" height="{size}"><use href="#i-{name}"/></svg>"##
    )
}

#[cfg(test)]
mod tests;
