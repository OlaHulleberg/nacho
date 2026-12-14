use super::*;

pub(super) fn indicator(c: &Contributors, current: usize) -> UiNode {
    let mut nodes = Vec::new();
    for (index, step) in [Some(&c.entry), c.compute.as_ref(), c.agents.as_ref()]
        .into_iter()
        .enumerate()
    {
        let Some(provider) = step else { continue };
        if !nodes.is_empty() {
            nodes.push(text("·", UiTone::Muted))
        }
        nodes.push(text(
            &provider.metadata.label,
            if current == index {
                UiTone::Accent
            } else {
                UiTone::Muted
            },
        ));
    }
    row(Justify::Center, nodes)
}

pub(super) fn compute(s: &State, c: &Contributors) -> Vec<UiNode> {
    let Some(step) = &c.compute else {
        return Vec::new();
    };
    let label = &step.metadata.label;
    let mut nodes = vec![
        indicator(c, 1),
        icon(&step.metadata.icon),
        heading(
            "Remote compute",
            &format!("Connect {label} to run coding agents remotely."),
        ),
    ];
    if s.account["summary"]["boat_ready"] == true {
        nodes.push(text("Connected ✓", UiTone::Success));
        nodes.push(footer(quiet("back", "Back"), primary("next", "Continue →")));
        return nodes;
    }
    if s.use_cli {
        nodes.push(text("Local CLI token selected", UiTone::Success));
        nodes.push(quiet("cli", "Enter API key instead"));
    } else {
        nodes.push(input("compute_key", &format!("{label} API key"), true, ""));
        nodes.push(quiet("cli", "Use local boat CLI token"));
    }
    let connect = button(
        "connect",
        "Connect",
        ButtonVariant::Primary,
        None,
        &["compute_key"],
    );
    nodes.push(footer(
        quiet("back", "Back"),
        row(Justify::End, vec![quiet("next", "Skip for now"), connect]),
    ));
    nodes
}

pub(super) async fn agents(host: &impl Host, c: &Contributors) -> Vec<UiNode> {
    let mut nodes = vec![
        indicator(c, 2),
        heading(
            "Connect coding agents",
            "Sign in to the agents you use. You can add more in Settings.",
        ),
    ];
    if let Some(step) = &c.agents
        && let Ok(value) = host
            .call(&step.service, "onboarding_agents", Value::Null)
            .await
        && let Ok(rows) = serde_json::from_value::<Vec<UiNode>>(value)
    {
        nodes.extend(rows);
    }
    nodes.push(footer(quiet("back", "Back"), primary("finish", "Finish →")));
    nodes
}
