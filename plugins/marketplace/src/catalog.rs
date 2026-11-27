use std::sync::LazyLock;

use nacho_contracts::llm::ToolDef;
use nacho_contracts::runtime::{RuntimeReadiness, RuntimeTarget};
use nacho_contracts::ui::ThemePatch;
use serde::{Deserialize, Serialize};
use serde_json::json;

pub(crate) const TOKYO_NIGHT: &str = "nacho.theme.tokyo-night";
pub(crate) const ROSE_PINE: &str = "nacho.theme.rose-pine";
pub(crate) const NORDIC_FROST: &str = "nacho.theme.nord-frost";
pub(crate) const EMERALD_LAB: &str = "nacho.theme.emerald-matrix";
pub(crate) const WEB_FETCH: &str = "nacho.tool.web-fetch";
pub(crate) const JSON_QUERY: &str = "nacho.tool.json-query";
pub(crate) const DOCKER: &str = "nacho.runtime.docker";
pub(crate) const REVIEW_PROMPTS: &str = "nacho.workflow.prompts";

pub(crate) const DOCKER_SERVICE: &str = "service.runtime.docker";

const LABS: &str = "Nacho Labs";
const COMMUNITY: &str = "Community";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogKind {
    ThemePatch,
    Tool,
    Runtime,
    Banner,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogItem {
    pub id: String,
    pub name: String,
    pub tagline: String,
    pub description: String,
    pub category: String,
    pub icon: String,
    pub author: String,
    pub version: String,
    pub featured: bool,
    pub kind: CatalogKind,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CatalogReq {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub category: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogRes {
    pub items: Vec<CatalogItem>,
    pub installed_ids: Vec<String>,
    pub categories: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogInstallReq {
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogRecord {
    pub id: String,
    pub version: String,
}

impl CatalogRecord {
    pub(crate) fn from_item(item: &CatalogItem) -> Self {
        Self {
            id: item.id.clone(),
            version: item.version.clone(),
        }
    }
}

macro_rules! item {
    ($id:expr, $name:expr, $tagline:expr, $description:expr, $category:expr, $icon:expr, $author:expr, $version:expr, $featured:expr, $kind:expr) => {
        CatalogItem {
            id: $id.to_owned(),
            name: $name.to_owned(),
            tagline: $tagline.to_owned(),
            description: $description.to_owned(),
            category: $category.to_owned(),
            icon: $icon.to_owned(),
            author: $author.to_owned(),
            version: $version.to_owned(),
            featured: $featured,
            kind: $kind,
        }
    };
}

static ITEMS: LazyLock<Vec<CatalogItem>> = LazyLock::new(build_items);

fn build_items() -> Vec<CatalogItem> {
    let mut items = theme_items();
    items.extend(tool_items());
    items.extend(runtime_items());
    items.extend(workflow_items());
    items
}

fn theme_items() -> Vec<CatalogItem> {
    vec![
        item!(
            TOKYO_NIGHT,
            "Tokyo Night",
            "Deep indigo twilight with electric blue syntax.",
            "A late-night canvas inspired by Shinjuku neon: deep indigo surfaces, electric blue accents, and crisp syntax tones that stay legible for hours.",
            "Themes",
            "moon-star",
            LABS,
            "1.0.0",
            true,
            CatalogKind::ThemePatch
        ),
        item!(
            ROSE_PINE,
            "Rosé Pine",
            "Muted velvet obsidian with warm rose-gold light.",
            "Soft obsidian panels warmed by rose-gold accents and dusty lavender text. A calm, low-contrast palette for long review sessions.",
            "Themes",
            "sparkles",
            COMMUNITY,
            "1.0.0",
            false,
            CatalogKind::ThemePatch
        ),
        item!(
            NORDIC_FROST,
            "Nordic Frost",
            "Arctic slate with glacier cyan highlights.",
            "Cool arctic slate, frosted panels, and glacier cyan accents. Crisp, quiet, and built for focused engineering work.",
            "Themes",
            "snowflake",
            COMMUNITY,
            "1.0.0",
            false,
            CatalogKind::ThemePatch
        ),
        item!(
            EMERALD_LAB,
            "Emerald Lab",
            "Deep carbon with a neon emerald beam.",
            "A near-black carbon canvas lit by neon emerald accents and mint text. High contrast, terminal heritage, zero glare.",
            "Themes",
            "terminal",
            LABS,
            "1.0.0",
            false,
            CatalogKind::ThemePatch
        ),
    ]
}

fn tool_items() -> Vec<CatalogItem> {
    vec![
        item!(
            WEB_FETCH,
            "Web Fetch Tool",
            "Give your agent a real web_fetch(url) tool.",
            "Registers a live web_fetch tool backed by the kernel HTTP service. Your agent can pull documentation, changelogs, and API responses mid-turn.",
            "Tools",
            "globe",
            LABS,
            "1.0.0",
            true,
            CatalogKind::Tool
        ),
        item!(
            JSON_QUERY,
            "JSON Inspector Tool",
            "Validate and pretty-print JSON payloads.",
            "Adds a json_format(input) tool that parses, validates, and pretty-prints JSON so your agent can inspect large payloads without guessing.",
            "Tools",
            "braces",
            LABS,
            "1.0.0",
            false,
            CatalogKind::Tool
        ),
    ]
}

fn runtime_items() -> Vec<CatalogItem> {
    vec![item!(
        DOCKER,
        "Docker Sandbox",
        "Run agent turns inside an isolated container.",
        "Registers a Docker runtime target in the composer runtime dropdown so you can point any thread at an isolated sandbox with one click.",
        "Runtimes",
        "container",
        LABS,
        "1.0.0",
        true,
        CatalogKind::Runtime
    )]
}

fn workflow_items() -> Vec<CatalogItem> {
    vec![item!(
        REVIEW_PROMPTS,
        "Code Review Prompts",
        "One-click review and refactor prompts.",
        "Adds quick review and refactor prompt actions to the marketplace workbench so you can kick off a focused code pass instantly.",
        "Workflows",
        "wand-sparkles",
        COMMUNITY,
        "1.0.0",
        false,
        CatalogKind::Banner
    )]
}

pub(crate) fn all() -> &'static [CatalogItem] {
    ITEMS.as_slice()
}

pub(crate) fn find(id: &str) -> Option<&'static CatalogItem> {
    all().iter().find(|item| item.id == id)
}

pub(crate) fn categories() -> Vec<String> {
    vec![
        "Themes".to_owned(),
        "Tools".to_owned(),
        "Runtimes".to_owned(),
        "Workflows".to_owned(),
    ]
}

pub(crate) fn filter(query: &str, category: Option<&str>) -> Vec<CatalogItem> {
    let needle = query.trim().to_lowercase();
    all()
        .iter()
        .filter(|item| category.is_none_or(|wanted| item.category.eq_ignore_ascii_case(wanted)))
        .filter(|item| needle.is_empty() || matches(item, &needle))
        .cloned()
        .collect()
}

fn matches(item: &CatalogItem, needle: &str) -> bool {
    item.id.to_lowercase().contains(needle)
        || item.name.to_lowercase().contains(needle)
        || item.tagline.to_lowercase().contains(needle)
        || item.description.to_lowercase().contains(needle)
}

pub(crate) fn theme_patch(id: &str) -> Option<ThemePatch> {
    match id {
        TOKYO_NIGHT => Some(tokyo_night_patch()),
        ROSE_PINE => Some(rose_pine_patch()),
        NORDIC_FROST => Some(nordic_frost_patch()),
        EMERALD_LAB => Some(emerald_lab_patch()),
        _ => None,
    }
}

fn hex(value: &str) -> Option<String> {
    Some(value.to_owned())
}

fn tokyo_night_patch() -> ThemePatch {
    ThemePatch {
        mode: hex("dark"),
        canvas: hex("#0E101A"),
        surface: hex("#161927"),
        panel: hex("#1B1F2E"),
        hover: hex("#24283B"),
        code_bg: hex("#11131F"),
        user_bubble: hex("#283457"),
        border: hex("#2A2F45"),
        text: hex("#C0CAF5"),
        muted: hex("#7B85A8"),
        accent: hex("#7AA2F7"),
        success: hex("#9ECE6A"),
        warning: hex("#E0AF68"),
        danger: hex("#F7768E"),
        radius: Some(12),
    }
}

fn rose_pine_patch() -> ThemePatch {
    ThemePatch {
        mode: hex("dark"),
        canvas: hex("#12101B"),
        surface: hex("#191724"),
        panel: hex("#1F1D2E"),
        hover: hex("#26233A"),
        code_bg: hex("#17131F"),
        user_bubble: hex("#2A2438"),
        border: hex("#403D52"),
        text: hex("#E0DEF4"),
        muted: hex("#908CAA"),
        accent: hex("#EBBCBA"),
        success: hex("#9CCFD8"),
        warning: hex("#F6C177"),
        danger: hex("#EB6F92"),
        radius: Some(14),
    }
}

fn nordic_frost_patch() -> ThemePatch {
    ThemePatch {
        mode: hex("dark"),
        canvas: hex("#131720"),
        surface: hex("#1B212C"),
        panel: hex("#202734"),
        hover: hex("#2A3341"),
        code_bg: hex("#10141C"),
        user_bubble: hex("#2E3440"),
        border: hex("#3B4252"),
        text: hex("#E5E9F0"),
        muted: hex("#7B88A1"),
        accent: hex("#88C0D0"),
        success: hex("#A3BE8C"),
        warning: hex("#EBCB8B"),
        danger: hex("#BF616A"),
        radius: Some(10),
    }
}

fn emerald_lab_patch() -> ThemePatch {
    ThemePatch {
        mode: hex("dark"),
        canvas: hex("#090D0B"),
        surface: hex("#0F1512"),
        panel: hex("#131B17"),
        hover: hex("#1A2620"),
        code_bg: hex("#070A08"),
        user_bubble: hex("#15251E"),
        border: hex("#20362C"),
        text: hex("#D1FAE5"),
        muted: hex("#6B8F80"),
        accent: hex("#10B981"),
        success: hex("#34D399"),
        warning: hex("#FBBF24"),
        danger: hex("#F87171"),
        radius: Some(8),
    }
}

pub(crate) fn tool_def(id: &str) -> Option<ToolDef> {
    match id {
        WEB_FETCH => Some(web_fetch_def()),
        JSON_QUERY => Some(json_format_def()),
        _ => None,
    }
}

fn web_fetch_def() -> ToolDef {
    ToolDef {
        name: "web_fetch".to_owned(),
        description: "Fetch an absolute http or https URL and return the response body.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "description": "Absolute http or https URL to fetch"
                }
            },
            "required": ["url"]
        }),
    }
}

fn json_format_def() -> ToolDef {
    ToolDef {
        name: "json_format".to_owned(),
        description: "Validate and pretty-print a JSON payload.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "input": {
                    "type": "string",
                    "description": "JSON text to validate and pretty-print"
                }
            },
            "required": ["input"]
        }),
    }
}

pub(crate) fn runtime_target(id: &str) -> Option<RuntimeTarget> {
    match id {
        DOCKER => Some(docker_target()),
        _ => None,
    }
}

fn docker_target() -> RuntimeTarget {
    RuntimeTarget {
        id: "docker".to_owned(),
        plugin_id: "nacho.marketplace".to_owned(),
        service: DOCKER_SERVICE.to_owned(),
        label: "Docker".to_owned(),
        icon: "container".to_owned(),
        description: "Run agent turns inside an isolated Docker sandbox".to_owned(),
        priority: 40,
        readiness: RuntimeReadiness::Ready,
        status_detail: None,
    }
}
