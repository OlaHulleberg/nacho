use super::*;

fn count(n: u64, noun: &str) -> String {
    let suffix = if n == 1 { "" } else { "s" };
    format!("{n} {noun}{suffix}")
}

fn summary(data: &Value, c: &Contributors) -> String {
    let mut details = Vec::new();
    if let Some(n) = data["thread_count"].as_u64() {
        details.push(count(n, "thread"))
    }
    if data["boat_ready"] == true
        && let Some(provider) = &c.compute
    {
        details.push(format!("{} connected", provider.metadata.label));
    }
    if let Some(rows) = data["signed_in_harnesses"].as_array() {
        details.push(count(rows.len() as u64, "agent"))
    }
    if let Some(n) = data["plugin_count"].as_u64() {
        details.push(count(n, "plugin"))
    }
    details.join(" · ")
}

fn top(c: &Contributors) -> UiNode {
    footer(
        icon(&c.entry.metadata.icon),
        quiet("switch", "Switch account"),
    )
}

fn worker(s: &State) -> &str {
    s.account["worker_name"].as_str().unwrap_or("nacho-host-cf")
}

pub(super) fn existing(s: &State, c: &Contributors) -> Vec<UiNode> {
    let account = s.account["account"]
        .as_str()
        .unwrap_or(&c.entry.metadata.label);
    let details = summary(&s.account["summary"], c);
    let title = format!("{account} · {}", worker(s));
    let disclosure = format!(
        "Synced threads & settings live in your personal {} Worker.",
        c.entry.metadata.label
    );
    vec![
        top(c),
        heading("Welcome back!", "We found your Nacho cloud setup."),
        UiNode::Card {
            title: Some(title),
            tone: UiTone::Default,
            children: if details.is_empty() {
                vec![]
            } else {
                vec![text(details, UiTone::Muted)]
            },
        },
        row(
            Justify::Start,
            vec![icon("lock"), text(disclosure, UiTone::Muted)],
        ),
        quiet("pair", "Enter pairing code"),
        footer(
            quiet("local", "Start fresh locally"),
            primary("sync", "Sync & Continue"),
        ),
    ]
}

pub(super) fn new(s: &State, c: &Contributors) -> Vec<UiNode> {
    let label = &c.entry.metadata.label;
    vec![
        steps::indicator(c, 0),
        top(c),
        heading(
            "Set up Cloud Sync",
            "No Nacho cloud setup found on this account.",
        ),
        UiNode::Card {
            title: Some(format!("Worker: {}", worker(s))),
            tone: UiTone::Default,
            children: vec![text(
                format!("Durable Objects · R2 storage · Your {label} account"),
                UiTone::Muted,
            )],
        },
        footer(
            quiet("local", "Skip — use locally"),
            primary("deploy", &format!("Deploy to {label}")),
        ),
    ]
}

pub(super) fn error(s: &State, c: &Contributors) -> Vec<UiNode> {
    let title = match s.account["kind"].as_str() {
        Some("permission" | "auth" | "foreign_worker") => "Permission required".into(),
        _ => format!("Couldn’t reach {}", c.entry.metadata.label),
    };
    vec![
        icon(&c.entry.metadata.icon),
        display(&title, false, 32),
        UiNode::Card {
            title: Some("No changes were made.".into()),
            tone: UiTone::Warning,
            children: vec![text(
                "Retry only checks your account. It won’t deploy a Worker.",
                UiTone::Default,
            )],
        },
        quiet("pair", "Enter pairing code"),
        footer(quiet("local", "Use locally"), primary("discover", "Retry")),
    ]
}

pub(super) fn pair(s: &State) -> Vec<UiNode> {
    vec![
        heading(
            "Enter pairing code",
            "Use the details from your other device.",
        ),
        input(
            "worker_url",
            "Worker URL",
            false,
            s.account["worker_url"].as_str().unwrap_or_default(),
        ),
        input("deployment_id", "Deployment ID (optional)", false, ""),
        input("pair_code", "Pairing code", true, ""),
        footer(
            quiet("back", "Back"),
            button(
                "enroll",
                "Sync & Continue",
                ButtonVariant::Primary,
                None,
                &["worker_url", "deployment_id", "pair_code"],
            ),
        ),
    ]
}
