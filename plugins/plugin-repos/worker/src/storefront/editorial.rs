pub(super) const PICKS: &[&str] = &[
    "nacho.github",
    "nacho.provider.anthropic",
    "nacho.swarm",
    "nacho.runtime.cloudflare",
    "nacho.provider.ollama",
    "nacho.ui.theme-obsidian",
    "nacho.provider.openrouter",
    "nacho.orchestration",
    "nacho.provider.gemini",
    "nacho.codemode",
    "nacho.provider.deepseek",
    "nacho.ui.workbench",
];

pub(super) const FEATURED: &[&str] = &[
    "nacho.provider.ollama",
    "nacho.provider.gemini",
    "nacho.ui.theme-obsidian",
    "nacho.orchestration",
    "nacho.provider.openai",
    "nacho.provider.openrouter",
    "nacho.runtime.local",
    "nacho.tools.core",
    "nacho.codemode",
    "nacho.github",
    "nacho.provider.anthropic",
    "nacho.swarm",
    "nacho.runtime.cloudflare",
    "nacho.provider.deepseek",
    "nacho.ui.workbench",
    "nacho.provider.alibaba-token-plan",
    "nacho.provider.opencode-go",
    "nacho.runtime.registry",
    "nacho.providers",
];

const PLUGINS: &[(&str, &str, &str)] = &[
    (
        "nacho.github",
        "GitHub",
        "Create branches, review pull requests, and manage issues from your workspace.",
    ),
    (
        "nacho.provider.anthropic",
        "Anthropic",
        "Use Claude models for code generation, analysis, and longer conversations.",
    ),
    (
        "nacho.runtime.cloudflare",
        "Cloudflare Workers",
        "Run agent threads remotely on Cloudflare Workers.",
    ),
    (
        "nacho.ui.theme-obsidian",
        "Obsidian",
        "Warm paper daylight and obsidian night palettes with terracotta accents.",
    ),
    (
        "nacho.provider.gemini",
        "Google Gemini",
        "Bring Google’s Gemini models into your coding conversations.",
    ),
    (
        "nacho.swarm",
        "Swarm",
        "Coordinate multiple agents around a shared task board.",
    ),
    (
        "nacho.provider.ollama",
        "Ollama",
        "Chat with models running locally on your own machine.",
    ),
    (
        "nacho.codemode",
        "Codemode",
        "Give agents a workspace where they can run code and use tools together.",
    ),
    (
        "nacho.provider.openai",
        "OpenAI",
        "Use OpenAI models to reason through edits and write code.",
    ),
    (
        "nacho.orchestration",
        "Orchestration",
        "Delegate work to subagents and coordinate tasks across threads.",
    ),
    (
        "nacho.provider.deepseek",
        "DeepSeek",
        "Add DeepSeek models to your workspace’s model picker.",
    ),
    (
        "nacho.tools.core",
        "Core Tools",
        "Read and edit files with built-in tools for coding agents.",
    ),
    (
        "nacho.runtime.local",
        "Local Runtime",
        "Run agent threads against files and tools on this machine.",
    ),
    (
        "nacho.provider.openrouter",
        "OpenRouter",
        "Route conversations to different models through one provider.",
    ),
    (
        "nacho.projects",
        "Projects",
        "Organize projects and route threads to local workspaces.",
    ),
    (
        "nacho.ui.workbench",
        "Workbench",
        "Inspect file changes, agents, and thread history in the side drawer.",
    ),
    (
        "nacho.ui.conversation",
        "Conversation",
        "Read the conversation and compose prompts in the main workspace.",
    ),
    (
        "nacho.provider.alibaba-token-plan",
        "Alibaba Token Plan",
        "Access models included in your Alibaba Token Plan.",
    ),
    (
        "nacho.provider.opencode-go",
        "OpenCode Go",
        "Use models included in your OpenCode Go subscription.",
    ),
    (
        "nacho.accounts",
        "Accounts",
        "Manage account identities for plugins across the workspace.",
    ),
    (
        "nacho.providers",
        "Providers",
        "Manage credentials and route model requests to registered providers.",
    ),
    (
        "llm",
        "LLM",
        "Send model requests through one shared interface.",
    ),
    (
        "nacho.runtime.registry",
        "Runtime Registry",
        "Choose where each thread runs from registered runtime targets.",
    ),
    (
        "nacho.ui.sidebar",
        "Sidebar",
        "Switch projects and jump between threads in the left sidebar.",
    ),
    (
        "nacho.ui.shell",
        "Shell",
        "Arrange the workspace, its views, and its drawers.",
    ),
    (
        "nacho.ui-registry",
        "UI Registry",
        "Register views, themes, and layouts with the kernel.",
    ),
    (
        "nacho.durable-loop",
        "Nacho Harness",
        "Built-in Nacho agent execution harness with streaming, tool loops, and checkpoints.",
    ),
    (
        "session-log",
        "Session Log",
        "Keep a record of conversation events for each session.",
    ),
    (
        "nacho.plugin-repos",
        "Plugin Repos",
        "Sync signed plugin catalogs and manage WebAssembly updates.",
    ),
    (
        "nacho.plugin-devtools",
        "Plugin Devtools",
        "Inspect and develop plugins in your workspace.",
    ),
];

pub(super) fn copy(id: &str) -> Option<(&'static str, &'static str)> {
    PLUGINS
        .iter()
        .find(|(key, _, _)| *key == id)
        .map(|(_, title, summary)| (*title, *summary))
}

pub(super) fn artwork_id(id: &str) -> &str {
    match id {
        "nacho.llm" => "llm",
        "nacho.session-log" => "session-log",
        _ => id,
    }
}
