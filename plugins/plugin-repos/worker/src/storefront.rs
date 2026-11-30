use std::collections::BTreeMap;

use crate::{PluginEntryView, RepoIndexView, escape_html, fingerprint_from_hex};

const STOREFRONT_CSS: &str = include_str!("storefront.css");
const STOREFRONT_JS: &str = include_str!("storefront.js");

const SPOTLIGHT_IDS: [&str; 3] = [
    "nacho.plugin-devtools",
    "nacho.runtime-cloudflare",
    "nacho.swarm",
];

pub(crate) fn render(index: &RepoIndexView) -> String {
    let fp = fingerprint_from_hex(&index.repo.public_key);
    let owner = if index.repo.owner.trim().is_empty() {
        "Nacho"
    } else {
        index.repo.owner.trim()
    };
    let head = render_head(&index.repo.name);
    let topbar = render_topbar(&index.repo.name, owner, &index.repo.url);
    let hero = render_hero(index, owner, &fp);
    let categories = render_categories(&index.plugins);
    let cards = render_cards(&index.plugins, owner);
    let modal = render_modal();
    let footer = render_footer(&index.repo.url, owner, &fp);
    format!(
        "{head}<body>{topbar}<main class=\"wrap\">{hero}{categories}\
         <section class=\"grid\" id=\"store-grid\">{cards}</section>\
         <div class=\"empty\" id=\"store-empty\">No plugins match your search.</div>\
         {footer}</main>{modal}<script>{STOREFRONT_JS}</script></body></html>"
    )
}

fn render_head(title: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{} · Nacho Plugin Store</title>\
         <style>{STOREFRONT_CSS}</style></head>",
        escape_html(title)
    )
}

fn render_topbar(name: &str, owner: &str, url: &str) -> String {
    format!(
        "<header class=\"topbar\"><div class=\"topbar-inner\">\
         <div class=\"brand\"><div class=\"brand-mark\">{spark}</div>\
         <div><div class=\"brand-title\">{} <span class=\"owner-pill\">by {}</span></div>\
         <div class=\"brand-sub\">Signed WebAssembly Plugin Storefront</div></div></div>\
         <div class=\"search-wrap\">{search_icon}\
         <input id=\"store-search\" class=\"search-input\" type=\"search\" placeholder=\"Search plugins, providers, tools...\">\
         <span class=\"search-kbd\">/</span></div>\
         <button id=\"copy-repo-url\" class=\"copy-btn\" type=\"button\" data-url=\"{}\" data-label=\"Copy Repo URL\">\
         {copy_icon}<span>Copy Repo URL</span></button></div></header>",
        escape_html(name),
        escape_html(owner),
        escape_html(url),
        spark = icon_svg("sparkles", 20),
        search_icon = icon_svg("search", 15),
        copy_icon = icon_svg("copy", 14),
    )
}

fn render_hero(index: &RepoIndexView, owner: &str, fp: &str) -> String {
    let mut spotlight = String::new();
    for id in SPOTLIGHT_IDS {
        if let Some(plugin) = index.plugins.iter().find(|p| p.id == id) {
            spotlight.push_str(&render_spotlight_item(plugin));
        }
    }
    if spotlight.is_empty() {
        for plugin in index.plugins.iter().take(3) {
            spotlight.push_str(&render_spotlight_item(plugin));
        }
    }
    let desc = if index.repo.description.trim().is_empty() {
        "Cryptographically signed WebAssembly components built for instant hot-swapping in Nacho."
    } else {
        index.repo.description.trim()
    };
    format!(
        "<section class=\"hero\"><div class=\"hero-grid\"><div>\
         <div class=\"hero-eyebrow\">{shield} Official Signed Registry</div>\
         <h1>{}</h1><p>{}</p>\
         <div class=\"hero-meta\">\
         <span class=\"meta-chip verified\">{check} Ed25519 Verified</span>\
         <span class=\"meta-chip\">Owner: <strong>{}</strong></span>\
         <span class=\"meta-chip mono\">{}</span>\
         <span class=\"meta-chip\">{} plugins</span>\
         </div></div><div class=\"spotlight-stack\">{spotlight}</div></div>\
         <div style=\"margin-top:16px;font-size:12px;color:#98a0b8\" class=\"mono\">Fingerprint: {}</div>\
         </section>",
        escape_html(&index.repo.name),
        escape_html(desc),
        escape_html(owner),
        escape_html(&index.repo.url),
        index.plugins.len(),
        escape_html(fp),
        shield = icon_svg("shield", 13),
        check = icon_svg("check", 13),
    )
}

fn render_spotlight_item(plugin: &PluginEntryView) -> String {
    let cat = category_slug(&plugin.category);
    let desc = plugin_blurb(plugin);
    format!(
        "<div class=\"spotlight-item\" data-open-details=\"{}\">\
         <div class=\"app-icon sm ic-{cat}\">{}</div>\
         <div style=\"min-width:0;flex:1\"><div class=\"spotlight-title\">{}</div>\
         <div class=\"spotlight-sub\">{}</div></div>\
         <span class=\"cat-tag tag-{cat}\">{}</span></div>",
        escape_html(&plugin.id),
        category_icon(cat, 18),
        escape_html(&plugin.name),
        escape_html(&desc),
        escape_html(category_label(cat)),
    )
}

fn render_categories(plugins: &[PluginEntryView]) -> String {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for plugin in plugins {
        *counts.entry(category_slug(&plugin.category)).or_insert(0) += 1;
    }
    let mut pills = format!(
        "<button class=\"cat-pill active\" type=\"button\" data-cat=\"all\">\
         All <span class=\"cat-count\">{}</span></button>",
        plugins.len()
    );
    for cat in ["providers", "ui", "runtimes", "tools", "core", "themes", "other"] {
        if let Some(&count) = counts.get(cat) {
            pills.push_str(&format!(
                "<button class=\"cat-pill\" type=\"button\" data-cat=\"{cat}\">\
                 {} <span class=\"cat-count\">{count}</span></button>",
                escape_html(category_label(cat)),
            ));
        }
    }
    format!(
        "<div class=\"cat-bar\"><div class=\"cat-pills\">{pills}</div>\
         <div class=\"results-label\" id=\"results-count\">{} plugins</div></div>",
        plugins.len()
    )
}

fn render_cards(plugins: &[PluginEntryView], owner: &str) -> String {
    let mut out = String::new();
    for plugin in plugins {
        out.push_str(&render_card(plugin, owner));
    }
    out
}

fn render_card(plugin: &PluginEntryView, owner: &str) -> String {
    let cat = category_slug(&plugin.category);
    let kb = plugin.size_bytes.div_ceil(1024);
    let desc = plugin_blurb(plugin);
    let search_blob = format!(
        "{} {} {} {} {}",
        plugin.name, plugin.id, plugin.category, desc, owner
    )
    .to_ascii_lowercase();
    let provides = plugin.provides.join(", ");
    let requires = plugin.requires.join(", ");
    format!(
        "<article class=\"card\" data-cat=\"{cat}\" data-id=\"{id}\" data-name=\"{name}\" \
         data-version=\"{ver}\" data-kb=\"{kb}\" data-sha=\"{sha}\" data-wasm=\"{wasm}\" \
         data-source=\"{src}\" data-provides=\"{prov}\" data-requires=\"{req}\" \
         data-desc=\"{desc}\" data-search=\"{search}\">\
         <div class=\"card-head\"><div class=\"app-icon ic-{cat}\">{icon}</div>\
         <div class=\"card-title-col\"><h2 class=\"card-title\">{name}</h2>\
         <div class=\"card-sub\"><span>by {owner}</span><span>·</span>\
         <span class=\"mono\">v{ver}</span></div></div>\
         <span class=\"cat-tag tag-{cat}\">{cat_label}</span></div>\
         <p class=\"card-desc\">{desc}</p>\
         <div class=\"card-foot\"><div class=\"card-stats\"><span>{kb} KB</span>\
         <span>·</span><span class=\"mono\">{id}</span></div>\
         <div class=\"card-actions\">\
         <button class=\"btn-ghost\" type=\"button\" data-open-details=\"{id}\">Details</button>\
         <a class=\"btn-get\" href=\"{wasm}\">Get</a></div></div></article>",
        id = escape_html(&plugin.id),
        name = escape_html(&plugin.name),
        ver = escape_html(&plugin.version),
        sha = escape_html(&plugin.sha256),
        wasm = escape_html(&plugin.wasm_url),
        src = escape_html(&plugin.source_url),
        prov = escape_html(&provides),
        req = escape_html(&requires),
        desc = escape_html(&desc),
        search = escape_html(&search_blob),
        owner = escape_html(owner),
        icon = category_icon(cat, 22),
        cat_label = escape_html(category_label(cat)),
    )
}

fn render_modal() -> String {
    "<div id=\"plugin-modal\" class=\"modal-backdrop\"><div class=\"modal\">\
     <h2 id=\"m-name\" style=\"margin:0 0 6px;font-size:20px\"></h2>\
     <p id=\"m-desc\" style=\"margin:0 0 16px;color:#98a0b8;font-size:13.5px\"></p>\
     <div class=\"modal-row\"><span>Plugin ID</span><code id=\"m-id\"></code></div>\
     <div class=\"modal-row\"><span>Version</span><code id=\"m-ver\"></code></div>\
     <div class=\"modal-row\"><span>Bundle Size</span><span id=\"m-size\"></span></div>\
     <div class=\"modal-row\"><span>Provides</span><code id=\"m-provides\"></code></div>\
     <div class=\"modal-row\"><span>Requires</span><code id=\"m-requires\"></code></div>\
     <div class=\"modal-row\"><span>SHA-256</span><code id=\"m-sha\" style=\"word-break:break-all;text-align:right;max-width:340px\"></code></div>\
     <div class=\"modal-actions\">\
     <a id=\"m-source\" class=\"btn-ghost\" target=\"_blank\" rel=\"noopener\">View Source</a>\
     <a id=\"m-download\" class=\"btn-get\">Download .wasm</a>\
     <button id=\"modal-close\" class=\"btn-ghost\" type=\"button\">Close</button>\
     </div></div></div>"
        .to_owned()
}

fn render_footer(url: &str, owner: &str, fp: &str) -> String {
    format!(
        "<footer class=\"footer\"><div><strong>{}</strong> · Maintained by {} · \
         <span class=\"mono\">Ed25519 {}</span></div>\
         <div class=\"footer-links\">\
         <a href=\"/index.json\">/index.json</a>\
         <a href=\"/pubkey\">/pubkey</a>\
         <a href=\"/health\">/health</a>\
         <a href=\"https://getnacho.app\">getnacho.app</a>\
         <a href=\"https://nachobot.dev\">Docs</a></div></footer>",
        escape_html(url),
        escape_html(owner),
        escape_html(fp),
    )
}

fn plugin_blurb(plugin: &PluginEntryView) -> String {
    let trimmed = plugin.summary.trim();
    if !trimmed.is_empty() {
        return trimmed.to_owned();
    }
    format!(
        "Signed {} plugin component ({}) for the Nacho Cordis microkernel.",
        category_label(category_slug(&plugin.category)),
        plugin.id
    )
}

fn category_slug(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "providers" => "providers",
        "ui" => "ui",
        "runtimes" => "runtimes",
        "tools" => "tools",
        "core" => "core",
        "themes" => "themes",
        _ => "other",
    }
}

fn category_label(slug: &str) -> &'static str {
    match slug {
        "providers" => "Providers",
        "ui" => "UI",
        "runtimes" => "Runtimes",
        "tools" => "Tools",
        "core" => "Core",
        "themes" => "Themes",
        _ => "Plugins",
    }
}

fn category_icon(slug: &str, size: u16) -> String {
    match slug {
        "providers" => icon_svg("cpu", size),
        "ui" => icon_svg("layout", size),
        "runtimes" => icon_svg("cloud", size),
        "tools" => icon_svg("wrench", size),
        "core" => icon_svg("layers", size),
        "themes" => icon_svg("palette", size),
        _ => icon_svg("package", size),
    }
}

fn icon_svg(name: &str, size: u16) -> String {
    let path = match name {
        "sparkles" => "<path d=\"M12 3l1.9 5.1L19 10l-5.1 1.9L12 17l-1.9-5.1L5 10l5.1-1.9z\"/><path d=\"M19 3v4M21 5h-4M5 17v4M7 19H3\"/>",
        "search" => "<circle cx=\"11\" cy=\"11\" r=\"7\"/><path d=\"M21 21l-4.3-4.3\"/>",
        "copy" => "<rect x=\"9\" y=\"9\" width=\"13\" height=\"13\" rx=\"2\"/><path d=\"M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1\"/>",
        "shield" => "<path d=\"M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z\"/>",
        "check" => "<path d=\"M20 6L9 17l-5-5\"/>",
        "cpu" => "<rect x=\"4\" y=\"4\" width=\"16\" height=\"16\" rx=\"2\"/><rect x=\"9\" y=\"9\" width=\"6\" height=\"6\"/><path d=\"M9 1v3M15 1v3M9 20v3M15 20v3M20 9h3M20 14h3M1 9h3M1 14h3\"/>",
        "layout" => "<rect x=\"3\" y=\"3\" width=\"18\" height=\"18\" rx=\"2\"/><path d=\"M3 9h18M9 21V9\"/>",
        "cloud" => "<path d=\"M17.5 19H9a7 7 0 1 1 6.71-9h1.79a4.5 4.5 0 1 1 0 9z\"/>",
        "wrench" => "<path d=\"M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z\"/>",
        "layers" => "<polygon points=\"12 2 2 7 12 12 22 7 12 2\"/><polyline points=\"2 17 12 22 22 17\"/><polyline points=\"2 12 12 17 22 12\"/>",
        "palette" => "<circle cx=\"13.5\" cy=\"6.5\" r=\".5\" fill=\"currentColor\"/><circle cx=\"17.5\" cy=\"10.5\" r=\".5\" fill=\"currentColor\"/><circle cx=\"8.5\" cy=\"7.5\" r=\".5\" fill=\"currentColor\"/><circle cx=\"6.5\" cy=\"12.5\" r=\".5\" fill=\"currentColor\"/><path d=\"M12 2C6.5 2 2 6.5 2 12s4.5 10 10 10c.93 0 1.5-.75 1.5-1.5 0-.39-.15-.74-.39-1.01-.23-.26-.38-.61-.38-.99 0-.83.67-1.5 1.5-1.5H16c2.76 0 5-2.24 5-5 0-4.42-4.03-8-9-8z\"/>",
        _ => "<path d=\"M16.5 9.4l-9-5.19M21 16V8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16z\"/>",
    };
    format!(
        "<svg width=\"{size}\" height=\"{size}\" viewBox=\"0 0 24 24\" fill=\"none\" \
         stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" \
         stroke-linejoin=\"round\">{path}</svg>"
    )
}
