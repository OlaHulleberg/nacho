use serde_json::{Value, json};

const PLUGINS_DOC: &str = include_str!("../../../docs/PLUGINS.md");
const UI_GUIDE_DOC: &str = include_str!("../../../docs/UI_GUIDE.md");
const PRIMITIVES_DOC: &str = include_str!("../../../docs/PLATFORM_PRIMITIVES.md");
const REPO_DOCS_URL: &str = "https://github.com/OlaHulleberg/nacho/tree/main/docs";

const TOPICS: [&str; 10] = [
    "overview",
    "plugins",
    "ui",
    "primitives",
    "wit-sdk",
    "services",
    "events",
    "ui-nodes",
    "slots-themes",
    "recipes",
];

pub(crate) fn read_topic(topic: &str) -> Value {
    let normalized = topic.trim().to_ascii_lowercase();
    let (resolved, content) = match normalized.as_str() {
        "" | "overview" => ("overview", overview_text()),
        "plugins" | "build-reload" | "permissions" => ("plugins", PLUGINS_DOC.to_owned()),
        "ui" | "ui-guide" => ("ui", UI_GUIDE_DOC.to_owned()),
        "primitives" | "platform-primitives" | "blank-canvas" => {
            ("primitives", PRIMITIVES_DOC.to_owned())
        }
        "wit-sdk" | "wit" | "sdk" => ("wit-sdk", section(PLUGINS_DOC, "## 2.", "## 4.")),
        "services" => ("services", section(PLUGINS_DOC, "## 4.", "## 5.")),
        "events" | "interceptors" => ("events", section(PLUGINS_DOC, "## 5.", "## 6.")),
        "slots-themes" | "slots" | "themes" => {
            ("slots-themes", section(UI_GUIDE_DOC, "## 1.", "## 3."))
        }
        "ui-nodes" | "nodes" => ("ui-nodes", section(UI_GUIDE_DOC, "## 3.", "## 4.")),
        "recipes" => ("recipes", section(UI_GUIDE_DOC, "## 4.", "")),
        _ => ("overview", overview_text()),
    };
    json!({
        "topic": resolved,
        "available_topics": TOPICS,
        "docs_url": REPO_DOCS_URL,
        "content": content
    })
}

fn overview_text() -> String {
    format!(
        "Nacho is a Cordis microkernel where UI surfaces, themes, layouts, tools, providers, \
         and runtimes are equal hot-swappable WASM Component (wasm32-wasip2) plugins.\n\
         Canonical docs: {REPO_DOCS_URL}\n\
         Topics: overview, plugins, ui, primitives, wit-sdk, services, events, slots-themes, ui-nodes, recipes.\n\
         Fast workflow:\n\
         - Instant live UI/theme changes (zero compile): call ui_inspect, then ui_set_theme, \
           ui_set_layout, or ui_register_surface.\n\
         - Stateful custom plugins: call plugin_scaffold, edit src/lib.rs, compile with \
           CARGO_TARGET_DIR=\"$HOME/.local/share/nacho/plugin-target\" cargo build --target \
           wasm32-wasip2 --release, then load live via plugin_load_file (local) or \
           plugin_load_wasm (remote).\n\
         - Manage plugins: plugin_list, plugin_enable, plugin_disable, plugin_unload, \
           plugin_revert, plugin_repo_list, plugin_install."
    )
}

fn section(doc: &str, start_heading: &str, end_heading: &str) -> String {
    let Some(start) = doc.find(start_heading) else {
        return doc.to_owned();
    };
    let tail = &doc[start..];
    if end_heading.is_empty() {
        return tail.to_owned();
    }
    match tail.find(end_heading) {
        Some(end) => tail[..end].trim_end().to_owned(),
        None => tail.to_owned(),
    }
}
