use nacho_contracts::commands::{RunCommandReq, RunCommandRes};
use nacho_contracts::services;

use crate::host::{Host, call_json};

pub(super) enum SlashOutcome {
    Send(String),
    Handled(Option<String>),
    Failed(String),
}

pub(super) async fn run<H: Host>(host: &H, session_id: &str, prompt: &str) -> SlashOutcome {
    let unchanged = || SlashOutcome::Send(prompt.to_owned());
    let Some(text) = prompt.trim().strip_prefix('/') else {
        return unchanged();
    };
    let (name, args) = text
        .split_once(char::is_whitespace)
        .map_or((text, ""), |(name, args)| (name, args.trim()));
    if name.is_empty() || name.contains('/') {
        return unchanged();
    }
    let request = RunCommandReq {
        session_id: session_id.to_owned(),
        name: name.to_owned(),
        args: args.to_owned(),
    };
    match call_json::<_, _, RunCommandRes>(host, services::COMMANDS, "run", &request).await {
        Ok(RunCommandRes {
            found: true,
            error: Some(error),
            ..
        }) => SlashOutcome::Failed(error),
        Ok(RunCommandRes {
            found: true,
            prompt: Some(prompt),
            ..
        }) => SlashOutcome::Send(prompt),
        Ok(RunCommandRes {
            found: true,
            banner,
            ..
        }) => SlashOutcome::Handled(banner),
        _ => unchanged(),
    }
}
