#[derive(Clone, Copy)]
pub(super) struct Icon {
    pub(super) label: &'static str,
    glyph: char,
    path: &'static str,
}

impl Icon {
    pub(super) fn svg(self) -> String {
        let Self { label, glyph, path } = self;
        format!(
            r#"<svg viewBox="0 0 16 16" aria-label="{label}" data-glyph="{glyph}" fill="none" stroke="currentColor" stroke-width="1.55" stroke-linecap="round" stroke-linejoin="round"><path d="{path}"/></svg>"#
        )
    }
}

const fn icon(label: &'static str, glyph: char, path: &'static str) -> Icon {
    Icon { label, glyph, path }
}

pub(super) const THOUGHT: Icon = icon(
    "Thought",
    '◌',
    "M4 10a3 3 0 0 1-.7-5.9 3.2 3.2 0 0 1 5.8-1.3 2.7 2.7 0 0 1 4.1 2.1A2.8 2.8 0 0 1 12 10a3 3 0 0 1-4.9.3A2.6 2.6 0 0 1 4 10ZM4.5 13h.1M2 14.5h.1",
);
pub(super) const SHELL: Icon = icon(
    "Shell command",
    '$',
    "M3.5 2.5h9q2 0 2 2v7q0 2-2 2h-9q-2 0-2-2v-7q0-2 2-2ZM4.5 6l2 2-2 2M8.5 10h3",
);
pub(super) const CODE: Icon = icon(
    "Run code",
    'C',
    "M4.5 4.5 1.5 8l3 3.5M11.5 4.5l3 3.5-3 3.5M9.5 2.5l-3 11",
);
pub(super) const FILES: Icon = icon(
    "File activity",
    'F',
    "M5.5 10V3q0-1.5 1.5-1.5h4l3 3V10q0 1.5-1.5 1.5H7Q5.5 11.5 5.5 10ZM2 5v7.5q0 2 2 2h6",
);
pub(super) const AGENT: Icon = icon(
    "Delegate task",
    'A',
    "M8 4.5v-3H6M4 4.5h8q2 0 2 2v5q0 2-2 2H4q-2 0-2-2v-5q0-2 2-2ZM5.5 8v2M10.5 8v2",
);
pub(super) const EXTENSION: Icon = icon(
    "Connected tool",
    '&',
    "M5 1.5v4M11 1.5v4M2.5 5.5h11M3.5 5.5v2a4.5 4.5 0 0 0 9 0v-2M8 12v2.5",
);
pub(super) const TOOL: Icon = icon(
    "Tool",
    'T',
    "M14 5a4 4 0 0 1-5 5l-4 4a2 2 0 0 1-3-3l4-4a4 4 0 0 1 5-5L8.5 4.5l3 3Z",
);

pub(super) fn lookup(name: &str) -> Option<Icon> {
    ICONS
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, mark)| *mark)
}

const ICONS: &[(&str, Icon)] = &[
    (
        "read_file",
        icon(
            "Read file",
            'R',
            "M1 8Q8-3 15 8 8 19 1 8ZM10 8a2 2 0 1 1-4 0 2 2 0 1 1 4 0Z",
        ),
    ),
    (
        "write_file",
        icon(
            "Write file",
            'W',
            "M3 13V3q0-1.5 1.5-1.5H9l4 4V13q0 1.5-1.5 1.5h-7Q3 14.5 3 13ZM8 6.5v5M5.5 9h5",
        ),
    ),
    (
        "edit_file",
        icon(
            "Edit file",
            'E',
            "M2 14l1-4 8-8q1-1 2 0l1 1q1 1 0 2l-8 8ZM9 4l3 3M9 14h5",
        ),
    ),
    (
        "list_files",
        icon(
            "List files",
            'L',
            "M1.5 5V4q0-1.5 1.5-1.5h3l2 2h5q1.5 0 1.5 1.5v6q0 1.5-1.5 1.5H3q-1.5 0-1.5-1.5ZM2 7h12",
        ),
    ),
    (
        "search_files",
        icon(
            "Search files",
            'S',
            "M11.5 6.5a5 5 0 1 1-10 0 5 5 0 1 1 10 0ZM10 10l4.5 4.5",
        ),
    ),
    (
        "web_fetch",
        icon(
            "Fetch page",
            'G',
            "M14.5 8a6.5 6.5 0 1 1-13 0 6.5 6.5 0 1 1 13 0ZM8 1.5q-5.5 6.5 0 13 5.5-6.5 0-13ZM1.5 8h13",
        ),
    ),
    (
        "web_search",
        icon(
            "Search web",
            'Q',
            "M14.5 8a6.5 6.5 0 1 1-13 0 6.5 6.5 0 1 1 13 0ZM11 5 9 9l-4 2 2-4Z",
        ),
    ),
    (
        "ask_user",
        icon(
            "Ask user",
            '?',
            "M2 14V4q0-2 2-2h8q2 0 2 2v6q0 2-2 2H5ZM6.5 5.5C7 3.5 10 4 9.5 6 9.3 7 8 7 8 7.7M8 10h.01",
        ),
    ),
    (
        "orchestrator_capabilities",
        icon(
            "Inspect capabilities",
            'O',
            "M6 1.5h4v4H6ZM8 5.5V8M3 10.5V8h10v2.5M1 10.5h4v4H1ZM11 10.5h4v4h-4Z",
        ),
    ),
    ("delegate_task", AGENT),
    (
        "task_status",
        icon("Task status", 'Z', "M1 8h3l2-6 3.5 12L12 8h3"),
    ),
    (
        "task_cancel",
        icon(
            "Cancel task",
            'X',
            "M5.5 1.5h5l4 4v5l-4 4h-5l-4-4v-5ZM6 6l4 4M10 6l-4 4",
        ),
    ),
    (
        "launch_thread",
        icon(
            "Start thread",
            '+',
            "M1.5 14V4q0-2 2-2h9q2 0 2 2v6q0 2-2 2H5ZM8 4.5v5M5.5 7h5",
        ),
    ),
    (
        "list_threads",
        icon(
            "List threads",
            '=',
            "M1.5 10V3q0-1.5 1.5-1.5h7q1.5 0 1.5 1.5v3.5Q11.5 8 10 8H4ZM5 11.5h6.5l3 2.5V5.5",
        ),
    ),
    (
        "read_thread",
        icon(
            "Read thread",
            'r',
            "M1.5 14V4q0-2 2-2h9q2 0 2 2v6q0 2-2 2H5ZM5 5.5h6M5 8.5h3",
        ),
    ),
    (
        "set_thread_archived",
        icon(
            "Archive or restore thread",
            'H',
            "M1.5 2h13v3h-13ZM2.5 5v8.5h11V5M6 8h4",
        ),
    ),
    (
        "send_to_thread",
        icon(
            "Send to thread",
            '>',
            "M1.5 7 14.5 1.5 9 14.5 7 9ZM7 9l7.5-7.5",
        ),
    ),
    (
        "wait_thread",
        icon(
            "Wait for thread",
            'w',
            "M3 1.5h10M3 14.5h10M4 1.5V4q0 2 4 4t4 4v2.5M12 1.5V4q0 2-4 4t-4 4v2.5",
        ),
    ),
    (
        "swarm_title",
        icon(
            "Name swarm",
            '#',
            "M2.5 14.5V3Q5 1 8 2.5t5.5-.5v7Q11 11 8 9.5t-5.5.5",
        ),
    ),
    (
        "swarm_add",
        icon(
            "Add worker",
            'a',
            "M8 5a2.5 2.5 0 1 1-5 0 2.5 2.5 0 1 1 5 0ZM1 13.5q0-3.5 4.5-3.5t4.5 3.5M12.5 4.5v4M10.5 6.5h4",
        ),
    ),
    (
        "swarm_post",
        icon(
            "Post to swarm",
            'p',
            "M1.5 6h4l8-4v10l-8-3h-4ZM5.5 6v3M3.5 9l1.5 5h2",
        ),
    ),
    (
        "swarm_read",
        icon(
            "Read swarm board",
            'b',
            "M1.5 5q0-2 2-2h9q2 0 2 2v6q0 2-2 2h-9q-2 0-2-2ZM5 6v4M8 6v2M11 6v3",
        ),
    ),
    (
        "swarm_status",
        icon(
            "Swarm status",
            'i',
            "M8 5a2.5 2.5 0 1 1-5 0 2.5 2.5 0 1 1 5 0ZM1 13.5q0-3.5 4.5-3.5t4.5 3.5M11 3a2.5 2.5 0 0 1 0 5M12 10.5q3 .5 3 3",
        ),
    ),
    (
        "swarm_kill",
        icon(
            "Stop worker",
            'k',
            "M8 5a2.5 2.5 0 1 1-5 0 2.5 2.5 0 1 1 5 0ZM1 13.5q0-3.5 4.5-3.5t4.5 3.5M11 5l3 3M14 5l-3 3",
        ),
    ),
    (
        "nacho_docs",
        icon(
            "Read documentation",
            'd',
            "M8 4Q5 2 1.5 3v10Q5 12 8 14q3-2 6.5-1V3Q11 2 8 4v10",
        ),
    ),
    (
        "ui_inspect",
        icon(
            "Inspect interface",
            'u',
            "M6 2H2v4M10 2h4v4M2 10v4h4M14 10v4h-4M10 8a2 2 0 1 1-4 0 2 2 0 1 1 4 0Z",
        ),
    ),
    (
        "ui_set_theme",
        icon(
            "Set theme",
            'm',
            "M14.5 8a6.5 6.5 0 1 0-13 0A6.5 6.5 0 0 0 8 14.5c4 0-2-5 3-5q3.5 0 3.5-1.5ZM5 6h.01M8 4.5h.01M11 6h.01",
        ),
    ),
    (
        "ui_set_layout",
        icon(
            "Set layout",
            'l',
            "M1.5 4.5q0-2 2-2h9q2 0 2 2v7q0 2-2 2h-9q-2 0-2-2ZM6 3v10M6 7h8",
        ),
    ),
    (
        "ui_register_surface",
        icon(
            "Add surface",
            'n',
            "M7 13H4q-2 0-2-2V5q0-2 2-2h8q2 0 2 2v2M2 6h12M12 10v4M10 12h4",
        ),
    ),
    (
        "ui_remove_surface",
        icon(
            "Remove surface",
            '-',
            "M7 13H4q-2 0-2-2V5q0-2 2-2h8q2 0 2 2v2M2 6h12M10 12h4",
        ),
    ),
    (
        "plugin_list",
        icon(
            "List plugins",
            ':',
            "M2 2h4v4H2ZM10 2h4v4h-4ZM2 10h4v4H2ZM10 10h4v4h-4Z",
        ),
    ),
    (
        "plugin_enable",
        icon("Enable plugin", '^', "M4 2l10 6-10 6Z"),
    ),
    (
        "plugin_disable",
        icon("Disable plugin", '_', "M5 2.5v11M11 2.5v11"),
    ),
    (
        "plugin_revert",
        icon("Revert plugin", '<', "M2 2v5h5M2 7a6 6 0 1 1 1 5"),
    ),
    (
        "plugin_load_file",
        icon(
            "Load plugin file",
            'f',
            "M6 14H4q-1.5 0-1.5-1.5v-9Q2.5 2 4 2h5l4 4M11 15V8m-3 3 3-3 3 3",
        ),
    ),
    (
        "plugin_load_wasm",
        icon(
            "Load module",
            'B',
            "M1.5 4.5 8 1l6.5 3.5v7L8 15l-6.5-3.5ZM8 8v7M1.5 4.5 8 8l6.5-3.5",
        ),
    ),
    (
        "plugin_unload",
        icon("Unload plugin", 'x', "M2 10l6-8 6 8ZM2 13.5h12"),
    ),
    (
        "plugin_install",
        icon(
            "Install plugin",
            'I',
            "M8 1.5V10M4 6l4 4 4-4M2 10v3q0 1 1 1h10q1 0 1-1v-3",
        ),
    ),
    (
        "plugin_scaffold",
        icon(
            "Scaffold plugin",
            'o',
            "M1.5 8 8 1.5 14.5 8 8 14.5ZM8 5.5v5M5.5 8h5",
        ),
    ),
    (
        "plugin_repo_list",
        icon(
            "List repositories",
            '~',
            "M1.5 4 8 1l6.5 3L8 7ZM1.5 8 8 11l6.5-3M1.5 12 8 15l6.5-3",
        ),
    ),
    (
        "plugin_repo_add",
        icon(
            "Add repository",
            '*',
            "M1.5 4 8 1l6.5 3L8 7ZM1.5 8 7 10.5M1.5 12 7 14.5M12 9v5M9.5 11.5h5",
        ),
    ),
    (
        "plugin_repo_refresh",
        icon(
            "Refresh repositories",
            '%',
            "M14 2v5H9M2 14V9h5M14 7A6 6 0 0 0 3 4M2 9a6 6 0 0 0 11 3",
        ),
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn each_operation_has_distinct_geometry_and_terminal_glyph() {
        let mut paths = BTreeSet::new();
        let mut glyphs = BTreeSet::new();
        let mut names = BTreeSet::new();
        for (name, _) in ICONS {
            assert!(names.insert(name), "{name}");
        }
        for icon in ICONS
            .iter()
            .map(|(_, icon)| *icon)
            .chain([SHELL, CODE, FILES, EXTENSION, TOOL])
        {
            assert!(paths.insert(icon.path), "{}", icon.label);
            assert!(glyphs.insert(icon.glyph), "{}", icon.label);
            assert!(icon.glyph.is_ascii_graphic(), "{}", icon.label);
            assert!(icon.svg().contains(r#"stroke="currentColor""#));
        }
    }
}
