export const REPO = "OlaHulleberg/nacho";
export const REPO_URL = `https://github.com/${REPO}`;
export const RELEASES_URL = `${REPO_URL}/releases`;

export const DOC_NAV = [
  {
    slug: "",
    href: "/docs/",
    title: "Documentation",
    short: "Overview",
    description: "Start here: how Nacho works, where to build plugins, and how to live-edit the UI.",
  },
  {
    slug: "plugins",
    href: "/docs/plugins/",
    raw: "/docs/plugins.md",
    source: "docs/PLUGINS.md",
    title: "Plugin Authoring & Devtools",
    short: "Plugins & WASM",
    description: "Build a WebAssembly plugin in Rust and swap it into a running workspace.",
    badge: "Guide",
  },
  {
    slug: "ui-guide",
    href: "/docs/ui-guide/",
    raw: "/docs/ui-guide.md",
    source: "docs/UI_GUIDE.md",
    title: "Live UI Editing & Surfaces",
    short: "UI & Themes",
    description: "Change a theme, add a widget, or replace a panel without restarting Nacho.",
    badge: "Guide",
  },
  {
    slug: "architecture",
    href: "/docs/architecture/",
    raw: "/docs/architecture.md",
    source: "docs/ARCHITECTURE.md",
    title: "System Architecture",
    short: "Architecture",
    description: "See how the kernel, plugins, and cloud runtimes keep your work in sync.",
    badge: "Deep dive",
  },
  {
    slug: "primitives",
    href: "/docs/primitives/",
    raw: "/docs/primitives.md",
    source: "docs/PLATFORM_PRIMITIVES.md",
    title: "Platform Primitives RFC",
    short: "Primitives RFC",
    description: "Explore the building blocks for timers, shortcuts, scrolling, and drag and drop.",
    badge: "RFC",
  },
];
